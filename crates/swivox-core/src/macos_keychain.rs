//! macOS 钥匙串零弹窗静默读写层（覆盖 Codex 与 Antigravity 等场景）：
//! 1. 所有查询与删除均限定在已解锁的默认登录钥匙串（`SecKeychainCopyDefault` + `SecKeychainGetStatus`）且包裹
//!    `SecKeychainSetUserInteractionAllowed(false)`，绝不触发 `KCdb::makeUnlocked()` 或跨分区读取弹窗。
//! 2. 跨进程共享条目（`allow_any_application = true`，如 Antigravity 的 `gemini/antigravity`）：
//!    先在进程内通过 `SecKeychainItemDelete` 静默清除任何旧分区（如 `cdhash:`）残留条目，再通过
//!    `/usr/bin/security -i` 管道写入带 `-A` 的新条目，使其 `partition_id` 为 `apple-tool:` 且 `applications` 为 `<null>`，
//!    与 Antigravity `language_server`（`go-keyring` -> `/usr/bin/security`）完全同分区，双向读写均零弹窗。

#[cfg(target_os = "macos")]
use std::io::Write;
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};

/// `/usr/bin/security -i` 单行输入安全上限（预留余量低于 4096 字节行缓冲上限）。
#[cfg(target_os = "macos")]
const SECURITY_INTERACTIVE_MAX_LINE_BYTES: usize = 3900;

/// 交互模式参数加双引号；服务名/账户名里的 `"` 与 `\` 需要转义。
fn quote(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 构造 `/usr/bin/security -i` 交互模式命令行（机密通过 stdin 管道传入，不暴露于进程 `argv`）。
pub fn add_generic_password_command(
    service: &str,
    account: &str,
    secret: &[u8],
    update_existing: bool,
    allow_any_application: bool,
) -> anyhow::Result<String> {
    validate_service_and_account(service, account)?;
    let mut command = String::from("add-generic-password");
    if update_existing {
        command.push_str(" -U");
    }
    command.push_str(&format!(" -s {} -a {}", quote(service), quote(account)));
    command.push_str(&format!(" -X {}", hex(secret)));
    if allow_any_application {
        command.push_str(" -A");
    }
    command.push('\n');
    Ok(command)
}

fn validate_service_and_account(service: &str, account: &str) -> anyhow::Result<()> {
    for value in [service, account] {
        anyhow::ensure!(
            !value.is_empty() && !value.contains(['\n', '\r', '\0']),
            "钥匙串服务名或账户名包含非法字符或为空"
        );
    }
    Ok(())
}

/// 检测当前用户的默认登录钥匙串（`login.keychain-db`）是否已处于解锁状态（全程零弹窗）。
pub fn is_default_keychain_unlocked() -> bool {
    #[cfg(target_os = "macos")]
    {
        imp::is_default_keychain_unlocked_native()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// 严格静默读取钥匙串密码：若默认钥匙串未解锁、条目不存在或当前进程不在免弹窗分区内，立即返回 `None`，绝不弹出系统密码框。
pub fn find_generic_password_silent(service: &str, account: &str) -> Option<Vec<u8>> {
    if validate_service_and_account(service, account).is_err() {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        imp::find_generic_password_silent_native(service, account)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// 读取钥匙串通用密码条目（仅限用户显式触发操作调用，绝不可在后台轮询中调用）：
/// 1. 优先尝试零弹窗静默读取（若用户已点「始终允许」，毫秒级返回且无弹窗）；
/// 2. 仅当默认登录钥匙串已解锁、目标条目确实存在且需要用户授权时，通过 macOS 官方
///    `SecKeychainFindGenericPassword` 发起一次系统原生授权确认弹窗。
pub fn find_generic_password_interactive(service: &str, account: &str) -> anyhow::Result<Vec<u8>> {
    validate_service_and_account(service, account)?;
    #[cfg(target_os = "macos")]
    {
        imp::find_generic_password_interactive_native(service, account)
    }
    #[cfg(not(target_os = "macos"))]
    {
        anyhow::bail!("macOS Keychain 仅在 macOS 平台可用")
    }
}

/// 静默检测指定钥匙串条目是否存在（不解密密码数据，绝不弹窗）。
pub fn has_generic_password_silent(service: &str, account: &str) -> bool {
    if validate_service_and_account(service, account).is_err() {
        return false;
    }
    #[cfg(target_os = "macos")]
    {
        imp::has_generic_password_silent_native(service, account)
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// 静默删除指定服务名与账户名的通用密码条目（直接移除索引元数据，不受 `partition_id` 限制，绝不弹窗）。
pub fn delete_generic_password(service: &str, account: &str) -> anyhow::Result<()> {
    validate_service_and_account(service, account)?;
    #[cfg(target_os = "macos")]
    {
        imp::delete_generic_password_native(service, account);
    }
    Ok(())
}

/// 静默写入（或更新）一条通用密码：
/// - 若默认登录钥匙串当前处于锁定状态（如刚唤醒尚未解锁），直接返回错误而不触发解锁弹窗；
/// - 当 `allow_any_application = true` 且载荷在 `security -i` 行缓冲内时，先用原生 API 静默删除任何旧分区同名条目，
///   再由 `/usr/bin/security -i` 新建带 `-A` 与 `partition_id = apple-tool:` 的条目，确保外部客户端（如 `go-keyring`）
///   启动与刷新时零密码弹窗。
pub fn add_generic_password(
    service: &str,
    account: &str,
    secret: &[u8],
    update_existing: bool,
    allow_any_application: bool,
) -> anyhow::Result<()> {
    validate_service_and_account(service, account)?;
    #[cfg(target_os = "macos")]
    {
        anyhow::ensure!(
            imp::is_default_keychain_unlocked_native(),
            "macOS 默认登录钥匙串当前未解锁，已跳过写入以避免系统密码弹窗"
        );

        if allow_any_application {
            let cmd_line =
                add_generic_password_command(service, account, secret, true, true)?;
            if cmd_line.len() <= SECURITY_INTERACTIVE_MAX_LINE_BYTES {
                if update_existing {
                    // 关键步骤：先在进程内静默删除可能带有旧 cdhash/teamid 分区的条目，
                    // 使后续 security -i 始终走「新建条目」路径而非「跨分区更新」，从而 100% 零弹窗！
                    imp::delete_generic_password_native(service, account);
                }
                return run_security_interactive_command(&cmd_line);
            }
        }

        imp::add_generic_password_native(
            service,
            account,
            secret,
            update_existing,
            allow_any_application,
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (secret, update_existing, allow_any_application);
        anyhow::bail!("macOS Keychain 仅在 macOS 平台可用")
    }
}

#[cfg(target_os = "macos")]
fn run_security_interactive_command(command_line: &str) -> anyhow::Result<()> {
    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(command_line.as_bytes())?;
    }
    let output = child.wait_with_output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("security -i 执行失败: {}", stderr.trim());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{c_char, c_void};
    use std::sync::Mutex;

    const ERR_SEC_SUCCESS: i32 = 0;
    const ERR_SEC_USER_CANCELED: i32 = -128;
    const ERR_SEC_AUTH_FAILED: i32 = -25293;
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_SEC_UNLOCK_STATE_STATUS: u32 = 1;
    const K_SEC_GENERIC_PASSWORD_ITEM_CLASS: u32 = u32::from_be_bytes(*b"genp");
    const K_SEC_ACCOUNT_ITEM_ATTR: u32 = u32::from_be_bytes(*b"acct");
    const K_SEC_SERVICE_ITEM_ATTR: u32 = u32::from_be_bytes(*b"svce");
    const K_SEC_LABEL_ITEM_ATTR: u32 = u32::from_be_bytes(*b"labl");

    /// `SecKeychainSetUserInteractionAllowed` 为进程级全局状态，使用互斥锁串行保护。
    static KEYCHAIN_UI_LOCK: Mutex<()> = Mutex::new(());

    #[repr(C)]
    struct SecKeychainAttribute {
        tag: u32,
        length: u32,
        data: *const c_void,
    }

    #[repr(C)]
    struct SecKeychainAttributeList {
        count: u32,
        attr: *const SecKeychainAttribute,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithBytes(
            alloc: *const c_void,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: u8,
        ) -> *const c_void;
        fn CFArrayGetCount(the_array: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(the_array: *const c_void, idx: isize) -> *mut c_void;
        fn CFRelease(cf: *const c_void);
    }

    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        fn SecKeychainGetUserInteractionAllowed(state: *mut u8) -> i32;
        fn SecKeychainSetUserInteractionAllowed(state: u8) -> i32;
        fn SecKeychainCopyDefault(keychain: *mut *mut c_void) -> i32;
        fn SecKeychainGetStatus(keychain: *const c_void, keychain_status: *mut u32) -> i32;

        fn SecKeychainFindGenericPassword(
            keychain_or_array: *const c_void,
            service_name_length: u32,
            service_name: *const c_char,
            account_name_length: u32,
            account_name: *const c_char,
            password_length: *mut u32,
            password_data: *mut *mut c_void,
            item_ref: *mut *mut c_void,
        ) -> i32;

        fn SecKeychainItemFreeContent(
            attr_list: *const SecKeychainAttributeList,
            data: *mut c_void,
        ) -> i32;

        fn SecKeychainItemModifyAttributesAndData(
            item_ref: *mut c_void,
            attr_list: *const SecKeychainAttributeList,
            length: u32,
            data: *const c_void,
        ) -> i32;

        fn SecKeychainItemDelete(item_ref: *mut c_void) -> i32;

        fn SecAccessCreate(
            descriptor: *const c_void,
            trusted_list: *const c_void,
            access_ref: *mut *mut c_void,
        ) -> i32;

        fn SecAccessCopyACLList(
            access_ref: *const c_void,
            acl_list: *mut *const c_void,
        ) -> i32;

        fn SecACLCopyContents(
            acl: *mut c_void,
            application_list: *mut *const c_void,
            description: *mut *const c_void,
            prompt_selector: *mut u16,
        ) -> i32;

        fn SecACLSetContents(
            acl: *mut c_void,
            application_list: *const c_void,
            description: *const c_void,
            prompt_selector: u16,
        ) -> i32;

        fn SecKeychainItemCreateFromContent(
            item_class: u32,
            attr_list: *const SecKeychainAttributeList,
            length: u32,
            data: *const c_void,
            keychain_ref: *mut c_void,
            initial_access: *mut c_void,
            item_ref: *mut *mut c_void,
        ) -> i32;
    }

    fn with_no_ui<T>(f: impl FnOnce() -> T) -> T {
        let _guard = KEYCHAIN_UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let mut prev: u8 = 1;
            let _ = SecKeychainGetUserInteractionAllowed(&mut prev);
            let _ = SecKeychainSetUserInteractionAllowed(0);
            let out = f();
            let _ = SecKeychainSetUserInteractionAllowed(prev);
            out
        }
    }

    /// 获取已处于解锁状态的默认用户钥匙串句柄；若钥匙串已锁定或不存在则立即返回 `None`，
    /// 避免传入 `NULL` 搜索列表导致 `securityd` 对其它锁定钥匙串发起 `KCdb::makeUnlocked()` 弹窗请求。
    fn with_unlocked_default_keychain<T>(f: impl FnOnce(*mut c_void) -> Option<T>) -> Option<T> {
        with_no_ui(|| unsafe {
            let mut kc_ref: *mut c_void = std::ptr::null_mut();
            if SecKeychainCopyDefault(&mut kc_ref) != ERR_SEC_SUCCESS || kc_ref.is_null() {
                return None;
            }
            let mut kc_status: u32 = 0;
            let status_rc = SecKeychainGetStatus(kc_ref, &mut kc_status);
            let unlocked =
                status_rc == ERR_SEC_SUCCESS && (kc_status & K_SEC_UNLOCK_STATE_STATUS) != 0;
            let out = if unlocked { f(kc_ref) } else { None };
            CFRelease(kc_ref);
            out
        })
    }

    pub(super) fn is_default_keychain_unlocked_native() -> bool {
        with_unlocked_default_keychain(|_| Some(true)).unwrap_or(false)
    }

    pub(super) fn has_generic_password_silent_native(service: &str, account: &str) -> bool {
        with_unlocked_default_keychain(|kc_ref| unsafe {
            let mut item_ref: *mut c_void = std::ptr::null_mut();
            let status = SecKeychainFindGenericPassword(
                kc_ref,
                service.len() as u32,
                service.as_ptr().cast(),
                account.len() as u32,
                account.as_ptr().cast(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut item_ref,
            );
            if !item_ref.is_null() {
                CFRelease(item_ref);
            }
            Some(status == ERR_SEC_SUCCESS)
        })
        .unwrap_or(false)
    }

    pub(super) fn find_generic_password_silent_native(
        service: &str,
        account: &str,
    ) -> Option<Vec<u8>> {
        with_unlocked_default_keychain(|kc_ref| unsafe {
            let mut pw_len: u32 = 0;
            let mut pw_data: *mut c_void = std::ptr::null_mut();
            let status = SecKeychainFindGenericPassword(
                kc_ref,
                service.len() as u32,
                service.as_ptr().cast(),
                account.len() as u32,
                account.as_ptr().cast(),
                &mut pw_len,
                &mut pw_data,
                std::ptr::null_mut(),
            );
            if status != ERR_SEC_SUCCESS || pw_data.is_null() {
                return None;
            }
            let bytes = if pw_len == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(pw_data.cast::<u8>(), pw_len as usize).to_vec()
            };
            let _ = SecKeychainItemFreeContent(std::ptr::null(), pw_data);
            Some(bytes)
        })
    }

    pub(super) fn find_generic_password_interactive_native(
        service: &str,
        account: &str,
    ) -> anyhow::Result<Vec<u8>> {
        if let Some(bytes) = find_generic_password_silent_native(service, account) {
            return Ok(bytes);
        }
        anyhow::ensure!(
            is_default_keychain_unlocked_native(),
            "macOS 默认登录钥匙串当前未解锁"
        );
        anyhow::ensure!(
            has_generic_password_silent_native(service, account),
            "钥匙串中未找到条目 ({service}/{account})"
        );

        let _guard = KEYCHAIN_UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        unsafe {
            let mut kc_ref: *mut c_void = std::ptr::null_mut();
            if SecKeychainCopyDefault(&mut kc_ref) != ERR_SEC_SUCCESS || kc_ref.is_null() {
                anyhow::bail!("无法打开 macOS 默认登录钥匙串");
            }
            let mut prev: u8 = 1;
            let _ = SecKeychainGetUserInteractionAllowed(&mut prev);
            let _ = SecKeychainSetUserInteractionAllowed(1);

            let mut pw_len: u32 = 0;
            let mut pw_data: *mut c_void = std::ptr::null_mut();
            let status = SecKeychainFindGenericPassword(
                kc_ref,
                service.len() as u32,
                service.as_ptr().cast(),
                account.len() as u32,
                account.as_ptr().cast(),
                &mut pw_len,
                &mut pw_data,
                std::ptr::null_mut(),
            );

            let _ = SecKeychainSetUserInteractionAllowed(prev);
            CFRelease(kc_ref);

            if status == ERR_SEC_SUCCESS {
                if pw_data.is_null() {
                    return Ok(Vec::new());
                }
                let bytes = if pw_len == 0 {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(pw_data.cast::<u8>(), pw_len as usize).to_vec()
                };
                let _ = SecKeychainItemFreeContent(std::ptr::null(), pw_data);
                return Ok(bytes);
            }

            match status {
                ERR_SEC_USER_CANCELED => {
                    anyhow::bail!("用户取消了钥匙串访问授权 (errSecUserCanceled)")
                }
                ERR_SEC_AUTH_FAILED => {
                    anyhow::bail!("钥匙串访问授权被拒绝 (errSecAuthFailed)")
                }
                ERR_SEC_ITEM_NOT_FOUND => {
                    anyhow::bail!("钥匙串中未找到条目 ({service}/{account})")
                }
                other => anyhow::bail!("读取钥匙串条目失败 (OSStatus={other})"),
            }
        }
    }

    pub(super) fn delete_generic_password_native(service: &str, account: &str) {
        let _ = with_unlocked_default_keychain(|kc_ref| unsafe {
            for _ in 0..8 {
                let mut item_ref: *mut c_void = std::ptr::null_mut();
                let status = SecKeychainFindGenericPassword(
                    kc_ref,
                    service.len() as u32,
                    service.as_ptr().cast(),
                    account.len() as u32,
                    account.as_ptr().cast(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &mut item_ref,
                );
                if status == ERR_SEC_SUCCESS && !item_ref.is_null() {
                    let del_status = SecKeychainItemDelete(item_ref);
                    CFRelease(item_ref);
                    if del_status != ERR_SEC_SUCCESS {
                        break;
                    }
                } else {
                    if !item_ref.is_null() {
                        CFRelease(item_ref);
                    }
                    break;
                }
            }
            Some(())
        });
    }

    /// 在内存中构造无限制 `SecAccessRef`（超大载荷无法走 `security -i` 时的进程内兜底）。
    unsafe fn create_allow_all_access(service: &str) -> anyhow::Result<*mut c_void> {
        let descriptor_cf = unsafe {
            CFStringCreateWithBytes(
                std::ptr::null(),
                service.as_ptr(),
                service.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        };
        anyhow::ensure!(!descriptor_cf.is_null(), "创建钥匙串 CFString 描述符失败");

        let mut access_ref: *mut c_void = std::ptr::null_mut();
        let create_status =
            unsafe { SecAccessCreate(descriptor_cf, std::ptr::null(), &mut access_ref) };
        if create_status != ERR_SEC_SUCCESS || access_ref.is_null() {
            unsafe { CFRelease(descriptor_cf) };
            anyhow::bail!("SecAccessCreate 失败 (OSStatus={create_status})");
        }

        let mut acl_list: *const c_void = std::ptr::null();
        if unsafe { SecAccessCopyACLList(access_ref, &mut acl_list) } == ERR_SEC_SUCCESS
            && !acl_list.is_null()
        {
            let count = unsafe { CFArrayGetCount(acl_list) };
            for idx in 0..count {
                let acl = unsafe { CFArrayGetValueAtIndex(acl_list, idx) };
                if acl.is_null() {
                    continue;
                }
                let mut app_list: *const c_void = std::ptr::null();
                let mut desc: *const c_void = std::ptr::null();
                let mut prompt_selector: u16 = 0;
                if unsafe {
                    SecACLCopyContents(acl, &mut app_list, &mut desc, &mut prompt_selector)
                } == ERR_SEC_SUCCESS
                {
                    let effective_desc = if desc.is_null() { descriptor_cf } else { desc };
                    let _ = unsafe {
                        SecACLSetContents(acl, std::ptr::null(), effective_desc, 0)
                    };
                    if !app_list.is_null() {
                        unsafe { CFRelease(app_list) };
                    }
                    if !desc.is_null() {
                        unsafe { CFRelease(desc) };
                    }
                }
            }
            unsafe { CFRelease(acl_list) };
        }

        unsafe { CFRelease(descriptor_cf) };
        Ok(access_ref)
    }

    pub(super) fn add_generic_password_native(
        service: &str,
        account: &str,
        secret: &[u8],
        update_existing: bool,
        allow_any_application: bool,
    ) -> anyhow::Result<()> {
        let res = with_unlocked_default_keychain(|kc_ref| {
            let inner: anyhow::Result<()> = (|| unsafe {
                if !allow_any_application {
                    let mut item_ref: *mut c_void = std::ptr::null_mut();
                    let find_status = SecKeychainFindGenericPassword(
                        kc_ref,
                        service.len() as u32,
                        service.as_ptr().cast(),
                        account.len() as u32,
                        account.as_ptr().cast(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        &mut item_ref,
                    );
                    if find_status == ERR_SEC_SUCCESS && !item_ref.is_null() {
                        if !update_existing {
                            CFRelease(item_ref);
                            anyhow::bail!("钥匙串条目已存在 ({service}/{account})");
                        }
                        let mod_status = SecKeychainItemModifyAttributesAndData(
                            item_ref,
                            std::ptr::null(),
                            secret.len() as u32,
                            secret.as_ptr().cast(),
                        );
                        CFRelease(item_ref);
                        if mod_status == ERR_SEC_SUCCESS {
                            return Ok(());
                        }
                    } else if !item_ref.is_null() {
                        CFRelease(item_ref);
                    } else if find_status != ERR_SEC_ITEM_NOT_FOUND
                        && find_status != ERR_SEC_SUCCESS
                    {
                        anyhow::bail!("查询钥匙串条目失败 (OSStatus={find_status})");
                    }
                }

                if allow_any_application || update_existing {
                    let mut existing_ref: *mut c_void = std::ptr::null_mut();
                    if SecKeychainFindGenericPassword(
                        kc_ref,
                        service.len() as u32,
                        service.as_ptr().cast(),
                        account.len() as u32,
                        account.as_ptr().cast(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        &mut existing_ref,
                    ) == ERR_SEC_SUCCESS
                        && !existing_ref.is_null()
                    {
                        let _ = SecKeychainItemDelete(existing_ref);
                        CFRelease(existing_ref);
                    }
                }

                let attrs = [
                    SecKeychainAttribute {
                        tag: K_SEC_SERVICE_ITEM_ATTR,
                        length: service.len() as u32,
                        data: service.as_ptr().cast(),
                    },
                    SecKeychainAttribute {
                        tag: K_SEC_ACCOUNT_ITEM_ATTR,
                        length: account.len() as u32,
                        data: account.as_ptr().cast(),
                    },
                    SecKeychainAttribute {
                        tag: K_SEC_LABEL_ITEM_ATTR,
                        length: service.len() as u32,
                        data: service.as_ptr().cast(),
                    },
                ];
                let attr_list = SecKeychainAttributeList {
                    count: attrs.len() as u32,
                    attr: attrs.as_ptr(),
                };

                let access_ref = if allow_any_application {
                    create_allow_all_access(service)?
                } else {
                    std::ptr::null_mut()
                };

                let mut created_item: *mut c_void = std::ptr::null_mut();
                let create_status = SecKeychainItemCreateFromContent(
                    K_SEC_GENERIC_PASSWORD_ITEM_CLASS,
                    &attr_list,
                    secret.len() as u32,
                    secret.as_ptr().cast(),
                    kc_ref,
                    access_ref,
                    &mut created_item,
                );

                if !created_item.is_null() {
                    CFRelease(created_item);
                }
                if !access_ref.is_null() {
                    CFRelease(access_ref);
                }

                anyhow::ensure!(
                    create_status == ERR_SEC_SUCCESS,
                    "写入钥匙串失败 (OSStatus={create_status})"
                );
                Ok(())
            })();
            Some(inner)
        });

        match res {
            Some(inner) => inner,
            None => anyhow::bail!("macOS 默认登录钥匙串当前未解锁"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_hex_encodes_secret_and_quotes_names() {
        let command =
            add_generic_password_command("Codex Auth", "cli|ab\"c", b"{\"t\":1}", true, false)
                .unwrap();
        assert!(command.starts_with("add-generic-password -U -s \"Codex Auth\" -a \"cli|ab\\\"c\""));
        assert!(command.contains(" -X 7b2274223a317d"));
        assert!(!command.contains("{\"t\""));
        assert!(!command.contains(" -A"));
        assert!(add_generic_password_command("a\nb", "c", b"x", false, false).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn shared_keychain_item_stamps_apple_tool_partition_and_reads_without_prompt() {
        if !is_default_keychain_unlocked() {
            return;
        }
        let service = format!("swivox-ephemeral-test-{}", std::process::id());
        let account = "shared-partition-check";
        let shared_secret = format!(
            "go-keyring-base64:{}",
            "eyJhY2Nlc3NfdG9rZW4iOiJ5YTI5LnRlc3QiLCJyZWZyZXNoX3Rva2VuIjoiMS8vdGVzdCJ9"
                .repeat(8)
        );

        delete_generic_password(&service, account).unwrap();
        // 先模拟历史版本创建的进程私有 cdhash 条目，验证后续覆盖写入能静默清理旧分区并切换为 apple-tool:
        imp::add_generic_password_native(&service, account, b"legacy-cdhash-entry", true, false)
            .unwrap();
        assert_eq!(
            find_generic_password_silent(&service, account).as_deref(),
            Some(b"legacy-cdhash-entry".as_slice())
        );

        add_generic_password(&service, account, shared_secret.as_bytes(), true, true).unwrap();

        // 1. 条目已存在，且非 apple-tool 分区进程静默读取立即返回（绝不阻塞弹窗）
        assert!(has_generic_password_silent(&service, account));
        let _ = find_generic_password_silent(&service, account);

        // 2. 验证外部 `/usr/bin/security`（等同 Antigravity language_server 的 go-keyring）拥有 apple-tool: 分区免弹窗读取权限
        let output = std::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", &service, "-a", account, "-w"])
            .output()
            .unwrap();
        delete_generic_password(&service, account).unwrap();
        assert!(!has_generic_password_silent(&service, account));

        assert!(output.status.success());
        let read_back = String::from_utf8(output.stdout).unwrap();
        assert_eq!(read_back.trim_end_matches('\n'), shared_secret);
    }
}
