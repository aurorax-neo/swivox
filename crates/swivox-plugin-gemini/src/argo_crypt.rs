//! `/Applications/Gemini.app`（`ArgoLib`）原生加密凭据直写引擎。
//!
//! 严格对齐实机 `Gemini.app` 内置 `argo::auth` 与 `argo::crypt` 格式：
//! - 根级 `~/Library/Application Support/com.google.GeminiMacOS/account_config`：
//!   明文 `argo.auth.AccountManagerConfig` Protobuf（18 字节，`active_user_alias = "user1"`, `credential_context = PROD(2)`）
//! - 账号凭据 `~/Library/Application Support/com.google.GeminiMacOS/Data/user1/auth`：
//!   `[0xcafeba2ecafeba2e LE 8B][preamble_len LE 4B][DataPreamble Protobuf][AES-256-GCM(StoredCredentialData Protobuf, AAD="")]`
//! - 加密主密钥来源：
//!   通过 macOS 官方 `SecKeychainFindGenericPassword` 从用户默认登录钥匙串只读获取
//!   `Gemini Safe Storage / Gemini Keys`（`argo.crypt.Keystore` Protobuf，`magic = 0xdeadbeee`），
//!   提取 `KEY_ID_CREDENTIALS (1)` 的 32 字节 AES-256 密钥并仅缓存在当前插件进程内存中（绝不落盘明文密钥）。

use std::sync::{Mutex, OnceLock};

use anyhow::{Context, bail};
use uuid::Uuid;

use crate::oauth::GEMINI_MACOS_OAUTH_SCOPES;

pub const GEMINI_SAFE_STORAGE_SERVICE: &str = "Gemini Safe Storage";
pub const GEMINI_SAFE_STORAGE_ACCOUNT: &str = "Gemini Keys";
pub const DEFAULT_ARGO_USER_ALIAS: &str = "user1";

pub const ARGO_KEYSTORE_MAGIC: i64 = 0xdead_beee;
pub const ARGO_CONTAINER_MAGIC: u64 = 0xcafe_ba2e_cafe_ba2e;
pub const ARGO_MAX_PREAMBLE_LEN: usize = 1024;

pub const KEY_ID_CREDENTIALS: i32 = 1;
pub const DATA_FORMAT_AES256_GCM: i32 = 1;
pub const CREDENTIAL_CONTEXT_PROD: i32 = 2;
pub const DEVICE_BIND_MODE_NONE: i32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArgoCredentialsKey {
    pub version: i32,
    pub key: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgoStoredCredentialInput {
    pub gaia_id: String,
    pub email: String,
    pub scopes: String,
    pub refresh_token: String,
    pub id_token: Option<String>,
    pub profile_name: Option<String>,
    pub is_fst: bool,
    pub device_bind_mode: i32,
}

impl ArgoStoredCredentialInput {
    pub fn native_gemini_default(
        gaia_id: String,
        email: String,
        refresh_token: String,
        id_token: Option<String>,
        profile_name: Option<String>,
    ) -> Self {
        Self {
            gaia_id,
            email,
            scopes: GEMINI_MACOS_OAUTH_SCOPES.join(" "),
            refresh_token,
            id_token,
            profile_name,
            is_fst: true,
            device_bind_mode: DEVICE_BIND_MODE_NONE,
        }
    }
}

static CACHED_ARGO_CREDENTIALS_KEY: OnceLock<Mutex<Option<ArgoCredentialsKey>>> = OnceLock::new();

fn cached_key_slot() -> &'static Mutex<Option<ArgoCredentialsKey>> {
    CACHED_ARGO_CREDENTIALS_KEY.get_or_init(|| Mutex::new(None))
}

thread_local! {
    /// 测试注入：`Some(Some(bytes))` 模拟钥匙串 Keystore 字节，`Some(None)` 模拟用户拒绝或无条目，`None` 走真实路径。
    static TEST_ARGO_KEYSTORE_BYTES: std::cell::RefCell<Option<Option<Vec<u8>>>> = const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
pub fn set_argo_keystore_bytes_for_tests(
    raw: Option<Option<Vec<u8>>>,
) -> Option<Option<Vec<u8>>> {
    TEST_ARGO_KEYSTORE_BYTES.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), raw))
}

// ---------- 精简零依赖 Protobuf 编解码 ----------

fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
            out.push(byte);
        } else {
            out.push(byte);
            break;
        }
    }
}

fn write_tag(out: &mut Vec<u8>, field_num: u32, wire_type: u8) {
    write_varint(out, ((field_num as u64) << 3) | (wire_type as u64));
}

fn write_varint_field(out: &mut Vec<u8>, field_num: u32, val: u64) {
    write_tag(out, field_num, 0);
    write_varint(out, val);
}

fn write_bytes_field(out: &mut Vec<u8>, field_num: u32, bytes: &[u8]) {
    write_tag(out, field_num, 2);
    write_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn write_string_field(out: &mut Vec<u8>, field_num: u32, s: &str) {
    write_bytes_field(out, field_num, s.as_bytes());
}

fn read_varint(buf: &[u8], pos: &mut usize) -> anyhow::Result<u64> {
    let mut res = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        if shift >= 64 {
            bail!("Protobuf varint 溢出");
        }
        res |= u64::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            return Ok(res);
        }
        shift += 7;
    }
    bail!("Protobuf varint 意外截断")
}

fn skip_field(buf: &[u8], pos: &mut usize, wire_type: u8) -> anyhow::Result<()> {
    match wire_type {
        0 => {
            let _ = read_varint(buf, pos)?;
        }
        1 => {
            anyhow::ensure!(*pos + 8 <= buf.len(), "Protobuf fixed64 截断");
            *pos += 8;
        }
        2 => {
            let len = read_varint(buf, pos)? as usize;
            anyhow::ensure!(*pos + len <= buf.len(), "Protobuf bytes 截断");
            *pos += len;
        }
        5 => {
            anyhow::ensure!(*pos + 4 <= buf.len(), "Protobuf fixed32 截断");
            *pos += 4;
        }
        other => bail!("不支持的 Protobuf wire_type: {other}"),
    }
    Ok(())
}

/// 编码 `argo.auth.AccountManagerConfig`（对应根级 `account_config` 文件；`user1` + `PROD(2)` 精确为 18 字节）。
pub fn encode_account_manager_config(user_alias: &str, credential_context: i32) -> Vec<u8> {
    let mut acc_cfg = Vec::with_capacity(user_alias.len() + 8);
    write_string_field(&mut acc_cfg, 1, user_alias);
    write_varint_field(&mut acc_cfg, 2, credential_context as u64);

    let mut out = Vec::with_capacity(user_alias.len() + acc_cfg.len() + 6);
    write_string_field(&mut out, 4, user_alias);
    write_bytes_field(&mut out, 6, &acc_cfg);
    out
}

/// 编码 `argo.auth.StoredCredentialData`（对应 `Data/user1/auth` 的 AES-256-GCM 明文载荷）。
pub fn encode_stored_credential_data(input: &ArgoStoredCredentialInput) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        !input.gaia_id.trim().is_empty(),
        "StoredCredentialData 缺少 gaia_id"
    );
    anyhow::ensure!(
        !input.email.trim().is_empty(),
        "StoredCredentialData 缺少 email"
    );
    anyhow::ensure!(
        !input.refresh_token.trim().is_empty(),
        "StoredCredentialData 缺少 refresh_token"
    );
    anyhow::ensure!(
        !input.scopes.trim().is_empty(),
        "StoredCredentialData 缺少 scopes"
    );

    let mut out = Vec::with_capacity(1024);
    write_string_field(&mut out, 1, input.gaia_id.trim());
    write_string_field(&mut out, 2, input.email.trim());
    write_string_field(&mut out, 3, input.scopes.trim());
    write_string_field(&mut out, 4, input.refresh_token.trim());
    if let Some(id_tok) = input
        .id_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        write_string_field(&mut out, 8, id_tok);
    }
    if let Some(name) = input
        .profile_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        write_string_field(&mut out, 10, name);
    }
    write_varint_field(&mut out, 14, u64::from(input.is_fst));
    write_varint_field(&mut out, 15, input.device_bind_mode as u64);
    Ok(out)
}

/// 解码 `argo.auth.StoredCredentialData`（用于自检与单元测试往返校验）。
pub fn decode_stored_credential_data(buf: &[u8]) -> anyhow::Result<ArgoStoredCredentialInput> {
    let mut pos = 0usize;
    let mut gaia_id = String::new();
    let mut email = String::new();
    let mut scopes = String::new();
    let mut refresh_token = String::new();
    let mut id_token = None;
    let mut profile_name = None;
    let mut is_fst = false;
    let mut device_bind_mode = 0i32;

    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field_num = (tag >> 3) as u32;
        let wire_type = (tag & 0x7) as u8;
        match (field_num, wire_type) {
            (1, 2) | (2, 2) | (3, 2) | (4, 2) | (8, 2) | (10, 2) => {
                let len = read_varint(buf, &mut pos)? as usize;
                anyhow::ensure!(pos + len <= buf.len(), "StoredCredentialData 字符串字段越界");
                let s = std::str::from_utf8(&buf[pos..pos + len])
                    .context("StoredCredentialData 字段非合法 UTF-8")?
                    .to_string();
                pos += len;
                match field_num {
                    1 => gaia_id = s,
                    2 => email = s,
                    3 => scopes = s,
                    4 => refresh_token = s,
                    8 => id_token = Some(s),
                    10 => profile_name = Some(s),
                    _ => {}
                }
            }
            (14, 0) => {
                is_fst = read_varint(buf, &mut pos)? != 0;
            }
            (15, 0) => {
                device_bind_mode = read_varint(buf, &mut pos)? as i32;
            }
            _ => skip_field(buf, &mut pos, wire_type)?,
        }
    }

    Ok(ArgoStoredCredentialInput {
        gaia_id,
        email,
        scopes,
        refresh_token,
        id_token,
        profile_name,
        is_fst,
        device_bind_mode,
    })
}

fn parse_key_data_msg(buf: &[u8]) -> anyhow::Result<(i32, i32, Vec<u8>)> {
    let mut pos = 0usize;
    let mut key_id = 0i32;
    let mut version = 0i32;
    let mut payload = Vec::new();
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field_num = (tag >> 3) as u32;
        let wire_type = (tag & 0x7) as u8;
        match (field_num, wire_type) {
            (1, 0) => key_id = read_varint(buf, &mut pos)? as i32,
            (2, 0) => version = read_varint(buf, &mut pos)? as i32,
            (4, 2) => {
                let len = read_varint(buf, &mut pos)? as usize;
                anyhow::ensure!(pos + len <= buf.len(), "KeyData.payload 越界");
                payload = buf[pos..pos + len].to_vec();
                pos += len;
            }
            _ => skip_field(buf, &mut pos, wire_type)?,
        }
    }
    Ok((key_id, version, payload))
}

/// 解析 macOS 钥匙串 `Gemini Safe Storage / Gemini Keys` 中的 `argo.crypt.Keystore` Protobuf，
/// 校验 `magic == 0xdeadbeee` 并返回版本最高的 `KEY_ID_CREDENTIALS (1)` 32 字节 AES-256 密钥。
pub fn parse_argo_keystore_credentials_key(raw: &[u8]) -> anyhow::Result<ArgoCredentialsKey> {
    let mut pos = 0usize;
    let mut magic: Option<i64> = None;
    let mut best: Option<ArgoCredentialsKey> = None;

    while pos < raw.len() {
        let tag = read_varint(raw, &mut pos)?;
        let field_num = (tag >> 3) as u32;
        let wire_type = (tag & 0x7) as u8;
        match (field_num, wire_type) {
            (1, 0) => {
                magic = Some(read_varint(raw, &mut pos)? as i64);
            }
            (2, 2) => {
                let len = read_varint(raw, &mut pos)? as usize;
                anyhow::ensure!(pos + len <= raw.len(), "Keystore.keys 越界");
                let slice = &raw[pos..pos + len];
                pos += len;
                let (key_id, version, payload) = parse_key_data_msg(slice)?;
                if key_id == KEY_ID_CREDENTIALS && payload.len() == 32 {
                    let mut key = [0u8; 32];
                    key.copy_from_slice(&payload);
                    if best.is_none_or(|cur| version >= cur.version) {
                        best = Some(ArgoCredentialsKey { version, key });
                    }
                }
            }
            _ => skip_field(raw, &mut pos, wire_type)?,
        }
    }

    match magic {
        Some(m) if m == ARGO_KEYSTORE_MAGIC => {}
        other => bail!(
            "Gemini 钥匙串 Keystore magic 校验失败（期望 0xdeadbeee，实际 {:?}）",
            other
        ),
    }

    best.context("Gemini 钥匙串 Keystore 中未找到有效的 KEY_ID_CREDENTIALS (32B) 主密钥")
}

/// 构造测试用 `argo.crypt.Keystore` Protobuf（仅用于单测与集成测试）。
#[doc(hidden)]
pub fn encode_argo_keystore_for_tests(keys: &[(i32, i32, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    write_varint_field(&mut out, 1, ARGO_KEYSTORE_MAGIC as u64);
    for &(key_id, version, payload) in keys {
        let mut kd = Vec::new();
        write_varint_field(&mut kd, 1, key_id as u64);
        write_varint_field(&mut kd, 2, version as u64);
        write_varint_field(&mut kd, 3, 1_700_000_000);
        write_bytes_field(&mut kd, 4, payload);
        write_bytes_field(&mut out, 2, &kd);
    }
    out
}

fn encode_data_preamble(
    key_id: i32,
    key_version: i32,
    nonce: &[u8; 12],
    ciphertext_len: usize,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(40);
    write_varint_field(&mut out, 1, key_id as u64);
    write_varint_field(&mut out, 2, key_version as u64);
    write_varint_field(&mut out, 3, DATA_FORMAT_AES256_GCM as u64);
    write_bytes_field(&mut out, 4, nonce);
    write_varint_field(&mut out, 5, ciphertext_len as u64);
    out
}

/// 按 `EncryptorImpl::Encrypt` 精确容器格式封装并加密 `Data/user1/auth`。
pub fn encrypt_argo_credentials_container(
    creds_key: &ArgoCredentialsKey,
    nonce: &[u8; 12],
    plaintext: &[u8],
) -> anyhow::Result<Vec<u8>> {
    let ciphertext =
        swivox_core::aead::aes256_gcm_seal_no_aad(&creds_key.key, nonce, plaintext)?;
    let preamble =
        encode_data_preamble(KEY_ID_CREDENTIALS, creds_key.version, nonce, ciphertext.len());
    anyhow::ensure!(
        preamble.len() <= ARGO_MAX_PREAMBLE_LEN,
        "DataPreamble 超出长度上限"
    );

    let mut out = Vec::with_capacity(12 + preamble.len() + ciphertext.len());
    out.extend_from_slice(&ARGO_CONTAINER_MAGIC.to_le_bytes());
    out.extend_from_slice(&(preamble.len() as u32).to_le_bytes());
    out.extend_from_slice(&preamble);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// 生成密码学安全的 12 字节随机 Nonce（源自 OS CSPRNG `Uuid::new_v4()`）。
pub fn random_gcm_nonce() -> [u8; 12] {
    let raw = *Uuid::new_v4().as_bytes();
    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&raw[..12]);
    nonce
}

/// 按 `EncryptorImpl::Decrypt` 精确格式解封并解密 `Data/user1/auth`（供单元测试验证字节级兼容性）。
pub fn decrypt_argo_credentials_container(
    creds_key: &ArgoCredentialsKey,
    container: &[u8],
) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(container.len() > 12, "Argo 凭据容器长度不足");
    let magic = u64::from_le_bytes(container[0..8].try_into().unwrap());
    anyhow::ensure!(
        magic == ARGO_CONTAINER_MAGIC,
        "Argo 凭据容器 magic 不匹配: 0x{magic:016x}"
    );
    let preamble_len = u32::from_le_bytes(container[8..12].try_into().unwrap()) as usize;
    anyhow::ensure!(
        preamble_len <= ARGO_MAX_PREAMBLE_LEN && 12 + preamble_len < container.len(),
        "Argo 凭据容器 preamble_len 异常: {preamble_len}"
    );
    let preamble_buf = &container[12..12 + preamble_len];
    let ciphertext = &container[12 + preamble_len..];

    let mut pos = 0usize;
    let mut key_id = 0i32;
    let mut key_version = 0i32;
    let mut data_format = 0i32;
    let mut nonce_vec = Vec::new();
    let mut declared_ct_len: Option<usize> = None;

    while pos < preamble_buf.len() {
        let tag = read_varint(preamble_buf, &mut pos)?;
        let field_num = (tag >> 3) as u32;
        let wire_type = (tag & 0x7) as u8;
        match (field_num, wire_type) {
            (1, 0) => key_id = read_varint(preamble_buf, &mut pos)? as i32,
            (2, 0) => key_version = read_varint(preamble_buf, &mut pos)? as i32,
            (3, 0) => data_format = read_varint(preamble_buf, &mut pos)? as i32,
            (4, 2) => {
                let len = read_varint(preamble_buf, &mut pos)? as usize;
                anyhow::ensure!(pos + len <= preamble_buf.len(), "DataPreamble.nonce 越界");
                nonce_vec = preamble_buf[pos..pos + len].to_vec();
                pos += len;
            }
            (5, 0) => declared_ct_len = Some(read_varint(preamble_buf, &mut pos)? as usize),
            _ => skip_field(preamble_buf, &mut pos, wire_type)?,
        }
    }

    anyhow::ensure!(
        key_id == KEY_ID_CREDENTIALS,
        "DataPreamble key_id 不匹配: {key_id}"
    );
    anyhow::ensure!(
        key_version == creds_key.version,
        "DataPreamble key_version 不匹配: {key_version}"
    );
    anyhow::ensure!(
        data_format == DATA_FORMAT_AES256_GCM,
        "DataPreamble data_format 不支持: {data_format}"
    );
    anyhow::ensure!(nonce_vec.len() == 12, "DataPreamble nonce 长度不为 12");
    if let Some(len) = declared_ct_len {
        anyhow::ensure!(
            len == ciphertext.len(),
            "DataPreamble ciphertext_len({len}) != 实际密文长度({})",
            ciphertext.len()
        );
    }

    let mut nonce = [0u8; 12];
    nonce.copy_from_slice(&nonce_vec);
    swivox_core::aead::aes256_gcm_open_no_aad(&creds_key.key, &nonce, ciphertext)
}

/// 检测本机是否具备 `Gemini Safe Storage / Gemini Keys` 钥匙串条目（零弹窗静默探测）。
pub fn gemini_safe_storage_available_silent() -> bool {
    if let Some(test_opt) = TEST_ARGO_KEYSTORE_BYTES.with(|slot| slot.borrow().clone()) {
        return test_opt.is_some();
    }
    if crate::session_vault::is_in_test_sandbox() {
        return false;
    }
    if cached_key_slot().lock().ok().is_some_and(|g| g.is_some()) {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        swivox_core::macos_keychain::has_generic_password_silent(
            GEMINI_SAFE_STORAGE_SERVICE,
            GEMINI_SAFE_STORAGE_ACCOUNT,
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// 获取 `Gemini.app` 的 `KEY_ID_CREDENTIALS` AES-256 加密密钥（仅驻留进程内存，绝不落盘）：
/// 1. 测试覆写模式优先返回测试 Keystore；
/// 2. 命中进程内存缓存直接返回（零钥匙串访问、零弹窗）；
/// 3. 尝试静默读取 `Gemini Safe Storage / Gemini Keys`（已点「始终允许」后全程零弹窗）；
/// 4. 仅在 `allow_interactive_prompt == true`（用户显式点击切换/启动）时通过 macOS 原生授权框读取一次。
pub fn load_argo_credentials_key(
    allow_interactive_prompt: bool,
) -> anyhow::Result<ArgoCredentialsKey> {
    if let Some(test_opt) = TEST_ARGO_KEYSTORE_BYTES.with(|slot| slot.borrow().clone()) {
        let raw = test_opt.context("测试模拟钥匙串不可用或用户拒绝")?;
        return parse_argo_keystore_credentials_key(&raw);
    }
    if crate::session_vault::is_in_test_sandbox() {
        bail!("测试沙箱未启用钥匙串直写模拟");
    }

    if let Ok(guard) = cached_key_slot().lock()
        && let Some(cached) = *guard
    {
        return Ok(cached);
    }

    #[cfg(target_os = "macos")]
    {
        let raw = if let Some(bytes) = swivox_core::macos_keychain::find_generic_password_silent(
            GEMINI_SAFE_STORAGE_SERVICE,
            GEMINI_SAFE_STORAGE_ACCOUNT,
        ) {
            bytes
        } else if allow_interactive_prompt {
            swivox_core::macos_keychain::find_generic_password_interactive(
                GEMINI_SAFE_STORAGE_SERVICE,
                GEMINI_SAFE_STORAGE_ACCOUNT,
            )?
        } else {
            bail!("未授权静默读取 Gemini Safe Storage 钥匙串条目");
        };

        let parsed = parse_argo_keystore_credentials_key(&raw)?;
        if let Ok(mut guard) = cached_key_slot().lock() {
            *guard = Some(parsed);
        }
        Ok(parsed)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = allow_interactive_prompt;
        bail!("当前平台暂不支持 macOS Gemini Safe Storage 直写")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_manager_config_matches_exact_18_byte_real_gemini_layout() {
        let bytes = encode_account_manager_config(DEFAULT_ARGO_USER_ALIAS, CREDENTIAL_CONTEXT_PROD);
        assert_eq!(bytes.len(), 18);
        assert_eq!(
            bytes,
            vec![
                0x22, 0x05, b'u', b's', b'e', b'r', b'1', // active_user_alias = "user1"
                0x32, 0x09, // stored_accounts[0] len=9
                0x0a, 0x05, b'u', b's', b'e', b'r', b'1', // user_alias = "user1"
                0x10, 0x02, // credential_context = PROD(2)
            ]
        );
    }

    #[test]
    fn keystore_parse_and_encrypted_credential_container_roundtrip() {
        let key_v1 = [0x11u8; 32];
        let key_v2 = [0x22u8; 32];
        let user_data_key = [0x33u8; 32];
        let ks_bytes = encode_argo_keystore_for_tests(&[
            (KEY_ID_CREDENTIALS, 1, &key_v1),
            (2, 1, &user_data_key),
            (KEY_ID_CREDENTIALS, 2, &key_v2),
        ]);

        let parsed_key = parse_argo_keystore_credentials_key(&ks_bytes).unwrap();
        assert_eq!(parsed_key.version, 2);
        assert_eq!(parsed_key.key, key_v2);

        let input = ArgoStoredCredentialInput::native_gemini_default(
            "112239466072982902756".to_string(),
            "marquestarik340@gmail.com".to_string(),
            "1//0g_test_refresh_token".to_string(),
            Some("eyJ.eyJzdWIiOiIxMTIyMzk0NjYwNzI5ODI5MDI3NTYifQ.sig".to_string()),
            Some("Marques".to_string()),
        );
        let pt = encode_stored_credential_data(&input).unwrap();
        let nonce = [0xabu8; 12];
        let container = encrypt_argo_credentials_container(&parsed_key, &nonce, &pt).unwrap();

        assert_eq!(&container[0..8], &ARGO_CONTAINER_MAGIC.to_le_bytes());
        let decrypted = decrypt_argo_credentials_container(&parsed_key, &container).unwrap();
        let decoded = decode_stored_credential_data(&decrypted).unwrap();
        assert_eq!(decoded, input);
        assert!(decoded.is_fst);
        assert_eq!(decoded.device_bind_mode, DEVICE_BIND_MODE_NONE);
    }
}
