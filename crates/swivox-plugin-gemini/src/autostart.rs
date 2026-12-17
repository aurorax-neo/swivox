//! Gemini 客户端开机自启动检测、原生注销与持久守护模块。
//!
//! 设计原则：
//! - 绝不修改客户端安装包内部任何已签名文件（零破坏代码签名、零提权要求）；
//! - 通过客户端官方偏好存储、原生登录项注销通知与用户级自启动目录清理协同工作，
//!   阻止 Gemini 及其后台启动器在系统登录时自动拉起并驻留。

#[cfg(target_os = "macos")]
use std::io::Write as _;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::process::{Command, Stdio};
#[cfg(target_os = "macos")]
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::process::{detect_running_gemini_launcher_pids, discover_gemini_installation};

/// macOS `Gemini.app` 与 `GeminiAppLauncher.app` 共享偏好域。
pub const GEMINI_SHARED_DEFAULTS_DOMAIN: &str = "com.google.GeminiMacOS.shareddata";
/// 通知 `GeminiAppLauncher.app` 调用 `SMAppService.mainApp.unregister()` 注销登录项。
pub const GEMINI_LAUNCHER_UNREGISTER_NOTIFICATION: &str =
    "com.google.GeminiMacOS.launcher.loginItemUnregistrationRequested";
/// 通知 `GeminiAppLauncher.app` 将实时 `SMAppService.mainApp.status` 同步写回共享偏好。
pub const GEMINI_LAUNCHER_SYNC_STATUS_NOTIFICATION: &str =
    "com.google.GeminiMacOS.launcher.loginItemStatusSyncRequested";
/// 通知 `GeminiAppLauncher.app` 优雅退出。
pub const GEMINI_LAUNCHER_QUIT_NOTIFICATION: &str = "com.google.GeminiMacOS.launcher.quitApp";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GeminiSharedAutostartPrefs {
    pub login_item_enabled: Option<bool>,
    pub has_pending_registration: Option<bool>,
    pub has_completed_initial_registration: Option<bool>,
    pub login_item_status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiAutostartStatus {
    /// Swivox 插件侧是否开启「禁止 Gemini 自启动」持久化守护。
    pub guard_enabled: bool,
    /// 客户端共享偏好中的 `loginItemEnabled`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pref_login_item_enabled: Option<bool>,
    /// 客户端共享偏好中的 `hasPendingLoginItemRegistration`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pref_pending_registration: Option<bool>,
    /// 客户端共享偏好中的 `hasCompletedInitialLoginItemRegistration`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pref_completed_initial_registration: Option<bool>,
    /// 系统登录项同步状态（如 `ENABLED` / `NOT_REGISTERED` / `NOT_FOUND` / `REQUIRES_APPROVAL`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_login_item_status: Option<String>,
    /// 后台辅助启动器（如 `GeminiAppLauncher`）当前是否运行中。
    pub launcher_running: bool,
    /// 检测到的用户级外部自启动条目（LaunchAgents / Run 键值 / XDG `.desktop`）。
    #[serde(default)]
    pub external_autostart_entries: Vec<String>,
    /// 综合判断：当前是否存在活跃或待触发的 Gemini 开机自启动项。
    pub autostart_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GeminiAutostartApplyOutcome {
    pub status: GeminiAutostartStatus,
    pub prefs_updated: bool,
    pub unregistered_login_item: bool,
    pub stopped_launcher_pids: usize,
    pub removed_external_entries: Vec<String>,
}

/// 解析 `com.google.GeminiMacOS.shareddata` 导出的 JSON 偏好字典。
pub fn parse_gemini_shared_prefs_json(raw_json: &str) -> GeminiSharedAutostartPrefs {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json) else {
        return GeminiSharedAutostartPrefs::default();
    };
    let obj = val.as_object();
    let get_bool = |key: &str| -> Option<bool> {
        obj.and_then(|m| m.get(key)).and_then(|v| {
            v.as_bool()
                .or_else(|| v.as_i64().map(|n| n != 0))
                .or_else(|| match v.as_str().map(str::trim) {
                    Some("1") | Some("true") | Some("TRUE") | Some("YES") => Some(true),
                    Some("0") | Some("false") | Some("FALSE") | Some("NO") => Some(false),
                    _ => None,
                })
        })
    };
    let get_str = |key: &str| -> Option<String> {
        obj.and_then(|m| m.get(key))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    };
    GeminiSharedAutostartPrefs {
        login_item_enabled: get_bool("loginItemEnabled"),
        has_pending_registration: get_bool("hasPendingLoginItemRegistration"),
        has_completed_initial_registration: get_bool("hasCompletedInitialLoginItemRegistration"),
        login_item_status: get_str("loginItemStatus"),
    }
}

/// 严格判定自启动条目名称/路径是否属于 Google Gemini 客户端，避免误伤 Swivox 或无关软件。
pub fn is_gemini_autostart_entry_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() || lower.contains("swivox") {
        return false;
    }
    lower == "gemini"
        || lower == "geminiapplauncher"
        || lower.starts_with("com.google.gemini")
        || lower.contains("geminiapplauncher")
        || lower.contains("geminimacos")
        || lower == "gemini.desktop"
        || lower == "google-gemini.desktop"
        || lower == "gemini.lnk"
        || lower == "google gemini.lnk"
}

/// 从 Windows 注册表 `Run` 命令字符串中提取主可执行文件名（如 `"C:\Users\gemini\...\Update.exe" --arg` -> `Update.exe`），
/// 避免仅对整条路径做子串匹配时在用户名为 `gemini` 的系统上误伤其他开机启动软件。
pub fn extract_windows_command_exe_name(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    let raw_exe = if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        &rest[..end]
    } else {
        let lower = trimmed.to_ascii_lowercase();
        if let Some(idx) = lower.find(".exe") {
            let after = idx + 4;
            if after == trimmed.len()
                || trimmed[after..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_whitespace() || c == '"' || c == ',')
            {
                &trimmed[..after]
            } else {
                trimmed.split_whitespace().next()?
            }
        } else {
            trimmed.split_whitespace().next()?
        }
    };
    let clean = raw_exe.trim();
    if clean.is_empty() {
        return None;
    }
    let basename = clean.rsplit(['\\', '/']).next().unwrap_or(clean).trim();
    (!basename.is_empty()).then(|| basename.to_string())
}

/// 严格判定 Windows `HKCU\...\Run` 注册表项是否属于 Google Gemini 客户端。
pub fn is_windows_gemini_run_entry(value_name: &str, command_line: &str) -> bool {
    if is_gemini_autostart_entry_name(value_name) {
        return true;
    }
    let Some(exe_name) = extract_windows_command_exe_name(command_line) else {
        return false;
    };
    let lower = exe_name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    is_gemini_autostart_entry_name(&lower) || is_gemini_autostart_entry_name(stem)
}

/// 综合偏好、系统登录项状态与外部自启条目，判定 Gemini 自启动是否仍处于活跃或待触发状态。
pub fn compute_gemini_autostart_active(
    prefs: &GeminiSharedAutostartPrefs,
    external_entries: &[String],
) -> bool {
    if !external_entries.is_empty() {
        return true;
    }
    if prefs.login_item_enabled == Some(true) || prefs.has_pending_registration == Some(true) {
        return true;
    }
    if let Some(ref status) = prefs.login_item_status {
        let up = status.trim().to_ascii_uppercase();
        if matches!(up.as_str(), "ENABLED" | "REQUIRES_APPROVAL") {
            return true;
        }
    }
    false
}

/// 扫描指定 `LaunchAgents` 目录中属于 Gemini 的 `.plist` 启动项（跨平台可单测）。
pub fn scan_macos_gemini_launch_agents_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !fname.to_ascii_lowercase().ends_with(".plist") {
            continue;
        }
        let stem = fname.trim_end_matches(".plist");
        if is_gemini_autostart_entry_name(stem) {
            found.push(path);
            continue;
        }
        if fname.to_ascii_lowercase().contains("gemini")
            && !fname.to_ascii_lowercase().contains("swivox")
            && let Ok(text) = std::fs::read_to_string(&path)
            && (text.contains("Gemini.app") || text.contains("GeminiAppLauncher"))
        {
            found.push(path);
        }
    }
    found.sort();
    found
}

/// 扫描 Linux XDG `autostart` 目录中未被 `Hidden=true` 禁用的 Gemini `.desktop` 条目（跨平台可单测）。
pub fn scan_linux_gemini_autostart_entries_in(autostart_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(autostart_dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !fname.to_ascii_lowercase().ends_with(".desktop") {
            continue;
        }
        if !is_gemini_autostart_entry_name(fname) {
            continue;
        }
        if let Ok(content) = std::fs::read_to_string(&path) {
            let disabled = content.lines().any(|raw| {
                let line = raw.trim();
                line.eq_ignore_ascii_case("Hidden=true")
                    || line.eq_ignore_ascii_case("X-GNOME-Autostart-enabled=false")
            });
            if !disabled {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// 将 Linux XDG `autostart` 目录中属于 Gemini 的 `.desktop` 标记为禁用（写入 `Hidden=true` 与 `X-GNOME-Autostart-enabled=false`）。
pub fn disable_linux_gemini_autostart_in(autostart_dir: &Path) -> anyhow::Result<Vec<String>> {
    let targets = scan_linux_gemini_autostart_entries_in(autostart_dir);
    let mut updated = Vec::new();
    for path in targets {
        let raw = std::fs::read_to_string(&path).unwrap_or_default();
        let mut lines: Vec<String> = raw
            .lines()
            .filter(|line| {
                let trimmed = line.trim();
                !trimmed.to_ascii_lowercase().starts_with("hidden=")
                    && !trimmed
                        .to_ascii_lowercase()
                        .starts_with("x-gnome-autostart-enabled=")
            })
            .map(ToString::to_string)
            .collect();
        if lines.is_empty() {
            lines.push("[Desktop Entry]".to_string());
        }
        lines.push("Hidden=true".to_string());
        lines.push("X-GNOME-Autostart-enabled=false".to_string());
        let next = format!("{}\n", lines.join("\n"));
        std::fs::write(&path, next)?;
        updated.push(path.display().to_string());
    }
    Ok(updated)
}

#[cfg(target_os = "macos")]
mod macos_impl {
    use super::*;
    use std::ffi::c_void;

    type CFNotificationCenterRef = *mut c_void;
    type CFStringRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFStringEncoding = u32;

    const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFNotificationCenterGetDistributedCenter() -> CFNotificationCenterRef;
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: isize,
            encoding: CFStringEncoding,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFNotificationCenterPostNotification(
            center: CFNotificationCenterRef,
            name: CFStringRef,
            object: *const c_void,
            user_info: CFDictionaryRef,
            deliver_immediately: u8,
        );
        fn CFRelease(cf: *const c_void);
    }

    /// 通过 macOS 原生 `CFNotificationCenterGetDistributedCenter` 投递分布式通知（零子进程开销、毫秒级）。
    pub fn post_distributed_notification(name: &str) -> bool {
        if name.trim().is_empty() {
            return false;
        }
        unsafe {
            let center = CFNotificationCenterGetDistributedCenter();
            if center.is_null() {
                return false;
            }
            let cf_name = CFStringCreateWithBytes(
                std::ptr::null(),
                name.as_ptr(),
                name.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
                0,
            );
            if cf_name.is_null() {
                return false;
            }
            CFNotificationCenterPostNotification(
                center,
                cf_name,
                std::ptr::null(),
                std::ptr::null(),
                1,
            );
            CFRelease(cf_name);
            true
        }
    }

    fn convert_plist_bytes_to_json(plist_bytes: &[u8]) -> Option<String> {
        if plist_bytes.is_empty() {
            return None;
        }
        let mut child = Command::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(plist_bytes);
        }
        let out = child.wait_with_output().ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn read_shared_prefs() -> GeminiSharedAutostartPrefs {
        // 优先从 cfprefsd 实时内存缓存导出偏好，避免 defaults write 或客户端更新后磁盘 .plist 延迟刷盘导致读到陈旧状态。
        if let Ok(exported) = Command::new("/usr/bin/defaults")
            .args(["export", GEMINI_SHARED_DEFAULTS_DOMAIN, "-"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            && exported.status.success()
            && let Some(json_str) = convert_plist_bytes_to_json(&exported.stdout)
        {
            let parsed = parse_gemini_shared_prefs_json(&json_str);
            if parsed != GeminiSharedAutostartPrefs::default() {
                return parsed;
            }
        }

        let Some(base) = directories::BaseDirs::new() else {
            return GeminiSharedAutostartPrefs::default();
        };
        let plist_path = base
            .home_dir()
            .join("Library/Preferences")
            .join(format!("{GEMINI_SHARED_DEFAULTS_DOMAIN}.plist"));
        if !plist_path.is_file() {
            return GeminiSharedAutostartPrefs::default();
        }
        let Ok(out) = Command::new("/usr/bin/plutil")
            .args(["-convert", "json", "-o", "-"])
            .arg(&plist_path)
            .stdin(Stdio::null())
            .output()
        else {
            return GeminiSharedAutostartPrefs::default();
        };
        if !out.status.success() {
            return GeminiSharedAutostartPrefs::default();
        }
        let json_str = String::from_utf8_lossy(&out.stdout);
        parse_gemini_shared_prefs_json(&json_str)
    }

    /// 锁定 `com.google.GeminiMacOS.shareddata` 防注册偏好，阻止客户端首次或后续启动时重新注册开机项。
    pub fn write_lock_autostart_prefs() -> anyhow::Result<bool> {
        let current = read_shared_prefs();
        let already_locked = current.has_completed_initial_registration == Some(true)
            && current.has_pending_registration != Some(true)
            && current.login_item_enabled == Some(false);
        if already_locked {
            return Ok(false);
        }
        for (key, val) in [
            ("hasCompletedInitialLoginItemRegistration", "true"),
            ("hasPendingLoginItemRegistration", "false"),
            ("loginItemEnabled", "false"),
        ] {
            let status = Command::new("/usr/bin/defaults")
                .args(["write", GEMINI_SHARED_DEFAULTS_DOMAIN, key, "-bool", val])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?;
            if !status.success() {
                anyhow::bail!("写入 macOS 偏好 {GEMINI_SHARED_DEFAULTS_DOMAIN}:{key} 失败");
            }
        }
        Ok(true)
    }

    pub fn user_launch_agents_dir() -> Option<PathBuf> {
        directories::BaseDirs::new().map(|b| b.home_dir().join("Library/LaunchAgents"))
    }

    pub fn stop_launcher_pids(bundle_path: Option<&str>) -> usize {
        let pids = detect_running_gemini_launcher_pids(bundle_path);
        if pids.is_empty() {
            return 0;
        }
        let _ = post_distributed_notification(GEMINI_LAUNCHER_QUIT_NOTIFICATION);
        for _ in 0..8 {
            std::thread::sleep(Duration::from_millis(120));
            if detect_running_gemini_launcher_pids(bundle_path).is_empty() {
                return pids.len();
            }
        }
        let remaining = detect_running_gemini_launcher_pids(bundle_path);
        for pid in &remaining {
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        for _ in 0..6 {
            std::thread::sleep(Duration::from_millis(120));
            if detect_running_gemini_launcher_pids(bundle_path).is_empty() {
                break;
            }
        }
        let stubborn = detect_running_gemini_launcher_pids(bundle_path);
        if !stubborn.is_empty() {
            for pid in &stubborn {
                let _ = Command::new("kill")
                    .args(["-KILL", &pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        pids.len()
    }

    /// 通过 `GeminiAppLauncher.app` 官方分布式通知安全注销 macOS `SMAppService.mainApp` 登录项。
    pub fn unregister_via_launcher_if_needed(
        bundle_path: Option<&str>,
        prefs_before: &GeminiSharedAutostartPrefs,
        stop_launcher_after: bool,
    ) -> (bool, usize) {
        let running_before = !detect_running_gemini_launcher_pids(bundle_path).is_empty();
        let status_needs_unregister = prefs_before
            .login_item_status
            .as_deref()
            .is_some_and(|s| {
                matches!(
                    s.trim().to_ascii_uppercase().as_str(),
                    "ENABLED" | "REQUIRES_APPROVAL"
                )
            })
            || prefs_before.login_item_enabled == Some(true)
            || prefs_before.has_pending_registration == Some(true);

        let mut temp_child = None;
        if !running_before
            && status_needs_unregister
            && let Some(bundle) = bundle_path
        {
            let helper_exe = Path::new(bundle)
                .join("Contents/Helpers/GeminiAppLauncher.app/Contents/MacOS/GeminiAppLauncher");
            if helper_exe.is_file()
                && let Ok(child) = swivox_core::macos_spawn::DisclaimedCommand::new(&helper_exe)
                    .stdin(swivox_core::macos_spawn::DisclaimedStdio::Null)
                    .stdout(swivox_core::macos_spawn::DisclaimedStdio::Null)
                    .stderr(swivox_core::macos_spawn::DisclaimedStdio::Null)
                    .spawn()
            {
                temp_child = Some(child);
                for _ in 0..10 {
                    std::thread::sleep(Duration::from_millis(100));
                    if !detect_running_gemini_launcher_pids(bundle_path).is_empty() {
                        std::thread::sleep(Duration::from_millis(350));
                        break;
                    }
                }
            }
        }
        let spawned_temp_launcher = temp_child.is_some();

        let mut unregistered = false;
        if running_before || spawned_temp_launcher || status_needs_unregister {
            unregistered = post_distributed_notification(GEMINI_LAUNCHER_UNREGISTER_NOTIFICATION);
            let _ = post_distributed_notification(GEMINI_LAUNCHER_SYNC_STATUS_NOTIFICATION);
            if running_before || spawned_temp_launcher {
                for _ in 0..12 {
                    std::thread::sleep(Duration::from_millis(120));
                    let latest = read_shared_prefs();
                    if let Some(ref st) = latest.login_item_status
                        && !matches!(
                            st.trim().to_ascii_uppercase().as_str(),
                            "ENABLED" | "REQUIRES_APPROVAL"
                        )
                    {
                        break;
                    }
                }
            }
        }

        let stopped = if spawned_temp_launcher || stop_launcher_after {
            stop_launcher_pids(bundle_path)
        } else {
            0
        };
        if let Some(ref mut child) = temp_child {
            let mut exited = false;
            for _ in 0..10 {
                if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
                    exited = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(80));
            }
            if !exited {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        (unregistered, stopped)
    }

    pub fn remove_gemini_launch_agents() -> Vec<String> {
        let Some(dir) = user_launch_agents_dir() else {
            return Vec::new();
        };
        let agents = scan_macos_gemini_launch_agents_in(&dir);
        let mut removed = Vec::new();
        for plist in agents {
            let _ = Command::new("/bin/launchctl")
                .args(["unload", "-w"])
                .arg(&plist)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if std::fs::remove_file(&plist).is_ok() {
                removed.push(plist.display().to_string());
            }
        }
        removed
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::*;

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    fn startup_dir() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|appdata| {
            PathBuf::from(appdata)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("Startup")
        })
    }

    pub fn scan_entries() -> Vec<String> {
        let mut found = Vec::new();
        if let Ok(values) = swivox_core::windows_read_current_user_string_values(RUN_KEY) {
            for (name, value) in values {
                let val_str = value.as_deref().unwrap_or("");
                if is_windows_gemini_run_entry(&name, val_str) {
                    found.push(format!("HKCU\\...\\Run\\{name}"));
                }
            }
        }
        if let Some(dir) = startup_dir()
            && let Ok(entries) = std::fs::read_dir(&dir)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(fname) = path.file_name().and_then(|s| s.to_str())
                    && is_gemini_autostart_entry_name(fname)
                {
                    found.push(path.display().to_string());
                }
            }
        }
        found
    }

    pub fn remove_entries() -> Vec<String> {
        let mut removed = Vec::new();
        if let Ok(values) = swivox_core::windows_read_current_user_string_values(RUN_KEY) {
            for (name, value) in values {
                let val_str = value.as_deref().unwrap_or("");
                if is_windows_gemini_run_entry(&name, val_str)
                    && swivox_core::windows_delete_current_user_value(RUN_KEY, &name).is_ok()
                {
                    removed.push(format!("HKCU\\...\\Run\\{name}"));
                }
            }
        }
        if let Some(dir) = startup_dir()
            && let Ok(entries) = std::fs::read_dir(&dir)
        {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(fname) = path.file_name().and_then(|s| s.to_str())
                    && is_gemini_autostart_entry_name(fname)
                    && std::fs::remove_file(&path).is_ok()
                {
                    removed.push(path.display().to_string());
                }
            }
        }
        removed
    }
}

#[cfg(target_os = "linux")]
fn linux_autostart_dir() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg).join("autostart"));
    }
    directories::BaseDirs::new().map(|d| d.config_dir().join("autostart"))
}

/// 探测本机 Gemini 客户端当前自启动配置、系统登录项状态与后台辅助进程状态（只读、无副作用）。
pub fn inspect_gemini_autostart_status(
    guard_enabled: bool,
    custom_app_path: Option<&str>,
) -> GeminiAutostartStatus {
    let install = discover_gemini_installation(custom_app_path);
    let launcher_running =
        !detect_running_gemini_launcher_pids(install.bundle_path.as_deref()).is_empty();

    #[cfg(target_os = "macos")]
    let (prefs, external_entries) = {
        let prefs = macos_impl::read_shared_prefs();
        let agents = macos_impl::user_launch_agents_dir()
            .map(|dir| {
                scan_macos_gemini_launch_agents_in(&dir)
                    .into_iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        (prefs, agents)
    };

    #[cfg(windows)]
    let (prefs, external_entries) = {
        let prefs = GeminiSharedAutostartPrefs::default();
        let entries = windows_impl::scan_entries();
        (prefs, entries)
    };

    #[cfg(target_os = "linux")]
    let (prefs, external_entries) = {
        let prefs = GeminiSharedAutostartPrefs::default();
        let entries = linux_autostart_dir()
            .map(|dir| {
                scan_linux_gemini_autostart_entries_in(&dir)
                    .into_iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        (prefs, entries)
    };

    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    let (prefs, external_entries) = (GeminiSharedAutostartPrefs::default(), Vec::new());

    let autostart_active = compute_gemini_autostart_active(&prefs, &external_entries);

    GeminiAutostartStatus {
        guard_enabled,
        pref_login_item_enabled: prefs.login_item_enabled,
        pref_pending_registration: prefs.has_pending_registration,
        pref_completed_initial_registration: prefs.has_completed_initial_registration,
        system_login_item_status: prefs.login_item_status,
        launcher_running,
        external_autostart_entries: external_entries,
        autostart_active,
    }
}

/// 立即执行一次完整的「禁止 Gemini 自启动」操作：
/// 锁止防注册偏好、通过官方分布式通知注销系统登录项、停止后台启动器（可选）并清理用户级外部自启项。
pub fn apply_disable_gemini_autostart(
    guard_enabled: bool,
    custom_app_path: Option<&str>,
    stop_launcher_if_running: bool,
) -> anyhow::Result<GeminiAutostartApplyOutcome> {
    let install = discover_gemini_installation(custom_app_path);

    #[cfg(target_os = "macos")]
    let (prefs_updated, unregistered_login_item, stopped_launcher_pids, removed_external_entries) = {
        let prefs_before = macos_impl::read_shared_prefs();
        let prefs_updated = macos_impl::write_lock_autostart_prefs()?;
        let (unreg, stopped) = macos_impl::unregister_via_launcher_if_needed(
            install.bundle_path.as_deref(),
            &prefs_before,
            stop_launcher_if_running,
        );
        let removed = macos_impl::remove_gemini_launch_agents();
        (prefs_updated, unreg, stopped, removed)
    };

    #[cfg(windows)]
    let (prefs_updated, unregistered_login_item, stopped_launcher_pids, removed_external_entries) = {
        let _ = (&install, stop_launcher_if_running);
        let removed = windows_impl::remove_entries();
        (false, !removed.is_empty(), 0, removed)
    };

    #[cfg(target_os = "linux")]
    let (prefs_updated, unregistered_login_item, stopped_launcher_pids, removed_external_entries) = {
        let _ = (&install, stop_launcher_if_running);
        let removed = linux_autostart_dir()
            .map(|dir| disable_linux_gemini_autostart_in(&dir))
            .transpose()?
            .unwrap_or_default();
        (false, !removed.is_empty(), 0, removed)
    };

    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    let (prefs_updated, unregistered_login_item, stopped_launcher_pids, removed_external_entries) = {
        let _ = (&install, stop_launcher_if_running);
        (false, false, 0, Vec::new())
    };

    let status = inspect_gemini_autostart_status(guard_enabled, custom_app_path);
    Ok(GeminiAutostartApplyOutcome {
        status,
        prefs_updated,
        unregistered_login_item,
        stopped_launcher_pids,
        removed_external_entries,
    })
}

/// 轻量防反弹守卫：当用户开启了「禁止 Gemini 自启动」时，在启动/切号/停止 Gemini 客户端前后静默锁止偏好并清除反弹注册。
pub fn enforce_gemini_autostart_guard_if_enabled(
    guard_enabled: bool,
    custom_app_path: Option<&str>,
    stop_launcher_if_running: bool,
) {
    if !guard_enabled {
        return;
    }
    let _ = apply_disable_gemini_autostart(true, custom_app_path, stop_launcher_if_running);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gemini_shared_prefs_json_variants() {
        let json = r#"{
            "hasCompletedInitialLoginItemRegistration": true,
            "hasPendingLoginItemRegistration": false,
            "loginItemEnabled": false,
            "loginItemStatus": "NOT_FOUND"
        }"#;
        let parsed = parse_gemini_shared_prefs_json(json);
        assert_eq!(parsed.has_completed_initial_registration, Some(true));
        assert_eq!(parsed.has_pending_registration, Some(false));
        assert_eq!(parsed.login_item_enabled, Some(false));
        assert_eq!(parsed.login_item_status.as_deref(), Some("NOT_FOUND"));
        assert!(!compute_gemini_autostart_active(&parsed, &[]));

        let active_json = r#"{
            "hasCompletedInitialLoginItemRegistration": true,
            "loginItemEnabled": true,
            "loginItemStatus": "ENABLED"
        }"#;
        let active = parse_gemini_shared_prefs_json(active_json);
        assert!(compute_gemini_autostart_active(&active, &[]));
    }

    #[test]
    fn autostart_entry_matcher_isolates_gemini_and_protects_swivox() {
        assert!(is_gemini_autostart_entry_name("Gemini"));
        assert!(is_gemini_autostart_entry_name("GeminiAppLauncher"));
        assert!(is_gemini_autostart_entry_name("com.google.GeminiMacOS.launcher"));
        assert!(is_gemini_autostart_entry_name("gemini.desktop"));
        assert!(is_gemini_autostart_entry_name("Gemini.lnk"));
        assert!(!is_gemini_autostart_entry_name("com.swivox.app.watcher"));
        assert!(!is_gemini_autostart_entry_name("swivox-plugin-gemini"));
        assert!(!is_gemini_autostart_entry_name("Google Chrome"));

        // Windows 用户名恰好包含 gemini 时，绝不能误判其他软件（如 Discord / Steam / Swivox）的开机启动项
        assert!(!is_windows_gemini_run_entry(
            "Discord",
            r#""C:\Users\gemini\AppData\Local\Discord\Update.exe" --processStart Discord.exe"#
        ));
        assert!(!is_windows_gemini_run_entry(
            "SwivoxWatcher",
            r#""C:\Users\gemini\AppData\Local\Programs\Swivox\swivox.exe" --autostart"#
        ));
        assert!(is_windows_gemini_run_entry(
            "GoogleGemini",
            r#""C:\Users\gemini\AppData\Local\Programs\Gemini\Gemini.exe" --background"#
        ));
        assert!(is_windows_gemini_run_entry(
            "Launcher",
            r"C:\Program Files\Google\Gemini\GeminiAppLauncher.exe --minimized"
        ));
    }

    #[test]
    fn scan_and_disable_linux_gemini_desktop_entries() {
        let dir = tempfile::tempdir().unwrap();
        let gemini_desktop = dir.path().join("gemini.desktop");
        let swivox_desktop = dir.path().join("swivox.desktop");
        std::fs::write(
            &gemini_desktop,
            "[Desktop Entry]\nType=Application\nName=Gemini\nExec=/usr/bin/gemini\n",
        )
        .unwrap();
        std::fs::write(
            &swivox_desktop,
            "[Desktop Entry]\nType=Application\nName=Swivox\nExec=/usr/bin/swivox --autostart\n",
        )
        .unwrap();

        let scanned = scan_linux_gemini_autostart_entries_in(dir.path());
        assert_eq!(scanned, vec![gemini_desktop.clone()]);

        let disabled = disable_linux_gemini_autostart_in(dir.path()).unwrap();
        assert_eq!(disabled.len(), 1);
        let after_content = std::fs::read_to_string(&gemini_desktop).unwrap();
        assert!(after_content.contains("Hidden=true"));
        assert!(after_content.contains("X-GNOME-Autostart-enabled=false"));
        assert!(scan_linux_gemini_autostart_entries_in(dir.path()).is_empty());
        // 不得修改无关的 swivox.desktop
        let swivox_after = std::fs::read_to_string(&swivox_desktop).unwrap();
        assert!(!swivox_after.contains("Hidden=true"));
    }

    #[test]
    fn scan_macos_launch_agents_detects_gemini_only() {
        let dir = tempfile::tempdir().unwrap();
        let gem = dir.path().join("com.google.GeminiMacOS.launcher.plist");
        let swiv = dir.path().join("com.swivox.app.watcher.plist");
        std::fs::write(&gem, "<plist><string>GeminiAppLauncher</string></plist>").unwrap();
        std::fs::write(&swiv, "<plist><string>Swivox</string></plist>").unwrap();

        let found = scan_macos_gemini_launch_agents_in(dir.path());
        assert_eq!(found, vec![gem]);
    }
}
