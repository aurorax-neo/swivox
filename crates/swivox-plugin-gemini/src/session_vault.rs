//! `/Applications/Gemini.app`（`com.google.GeminiMacOS`）原生客户端会话保险库（Session Vault）。
//!
//! 背景与原理（实机验证 `Gemini.app 1.153.4.1690` 磁盘布局）：
//! - 正式发行的 `PROD` 版 `Gemini.app`（`channel=PROD`）内部 `ArgoLib` 强制启用 Apple Team ID
//!   （`EQHXZ8M8AV.com.google.GeminiMacOS`）钥匙串 AEAD 加密：
//!   1. 命令行传入 `--refresh_token=` 会使 `JanusLibWrapperImpl` 置位 `disable_encryption = true`，
//!      触发 `argo_lib.cc:121` `"Encryption cannot be disabled in PROD builds"` -> `SIGABRT`；
//!   2. 真实登录态持久化在：
//!      - `~/Library/Application Support/com.google.GeminiMacOS/account_config`（根级账号索引）
//!      - `~/Library/Application Support/com.google.GeminiMacOS/Data/<user_alias>/auth`（AEAD 加密 OAuth 凭据）
//!        以及同目录下的 per-user 状态存储（`AvatarService.store*`、`OnboardingService_OTHER.store*`、`TOSConsent.store*`）
//!      - `~/Library/HTTPStorages/com.google.GeminiMacOS/`（WebView Cookie 存储）
//!        （同时向下兼容早期假定的 `config/account_config` + `config/auth_<alias>` 布局）
//! - 由于同一台 Mac 上 `EQHXZ8M8AV.com.google.GeminiMacOS` 钥匙串中的主密钥持久不变，
//!   本模块按 Swivox 账号 ID 在 `~/.swivox/plugins/data/gemini/app-sessions/<account_id>/` 下隔离快照：
//!   - 账号首次在 `Gemini.app` 内完成一次浏览器登录后自动捕获绑定（零钥匙串弹窗、零签名破坏）；
//!   - 后续启动、重启或多账号切换时，在 `Gemini.app` 停止状态下原子挂载目标账号的加密会话快照，
//!     使 `Gemini.app` 启动即处于目标账号已登录状态（即使多个账号在 `Gemini.app` 中同名为 `user1` 也能通过密文指纹精确隔离）。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use anyhow::Context;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::accounts::{GeminiAccount, GeminiPluginState, effective_gemini_accounts_path};

thread_local! {
    static TEST_APP_SUPPORT_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    static TEST_HTTP_STORAGES_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    static TEST_CACHES_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    /// 单元测试覆盖本机 `Gemini.app` 当前已登录的 GAIA ID：`Some(Some(id))` 表示已登录某 GAIA，
    /// `Some(None)` 表示尚未写入 GAIA，`None` 表示未启用 GAIA 测试覆写。
    static TEST_LIVE_GAIA_ID: std::cell::RefCell<Option<Option<String>>> = const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
pub fn set_gemini_app_support_dir_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_APP_SUPPORT_DIR.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

#[doc(hidden)]
pub fn set_gemini_http_storages_dir_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_HTTP_STORAGES_DIR.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

#[doc(hidden)]
pub fn set_gemini_caches_dir_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_CACHES_DIR.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

#[doc(hidden)]
pub fn set_live_gemini_gaia_id_for_tests(
    gaia_id: Option<Option<String>>,
) -> Option<Option<String>> {
    TEST_LIVE_GAIA_ID.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), gaia_id))
}

pub(crate) fn is_in_test_sandbox() -> bool {
    TEST_APP_SUPPORT_DIR.with(|slot| slot.borrow().is_some())
}

/// 从 Google OAuth `id_token`（JWT）的 payload 中提取权威 Google 账号唯一标识 `sub`（GAIA ID）。
pub fn extract_jwt_sub(id_token: Option<&str>) -> Option<String> {
    let raw = id_token?.trim();
    let payload_b64 = raw.split('.').nth(1)?.trim().trim_end_matches('=');
    if payload_b64.is_empty() {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let val: serde_json::Value = serde_json::from_slice(&decoded).ok()?;
    let sub = val.get("sub")?.as_str()?.trim();
    (!sub.is_empty()).then(|| sub.to_string())
}

/// 读取本机 `Gemini.app` 当前实际已登录账号的 GAIA ID（macOS 通过 `com.google.GeminiMacOS` 的
/// `spotlightIndexing.lastIndexedGaiaID` 权威获取，零钥匙串弹窗）。
pub fn read_live_gemini_app_gaia_id() -> Option<String> {
    if let Some(override_val) = TEST_LIVE_GAIA_ID.with(|slot| slot.borrow().clone()) {
        return override_val.and_then(|s| {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        });
    }
    if is_in_test_sandbox() {
        return None;
    }
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("defaults")
            .args([
                "read",
                "com.google.GeminiMacOS",
                "spotlightIndexing.lastIndexedGaiaID",
            ])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let raw = String::from_utf8_lossy(&out.stdout);
        let trimmed = raw.trim();
        if !trimmed.is_empty() && !trimmed.contains(char::is_whitespace) {
            return Some(trimmed.to_string());
        }
        None
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// 清空本机 `Gemini.app` 持久化在 UserDefaults 中的 `spotlightIndexing.lastIndexedGaiaID`，
/// 防止切换账号或重置登录态后残留旧账号 GAIA ID 导致新登录被误归属。
pub fn clear_live_gemini_app_gaia_id() {
    let updated_test = TEST_LIVE_GAIA_ID.with(|slot| {
        let mut borrow = slot.borrow_mut();
        if borrow.is_some() {
            *borrow = Some(None);
            true
        } else {
            false
        }
    });
    if updated_test || is_in_test_sandbox() {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("defaults")
            .args([
                "delete",
                "com.google.GeminiMacOS",
                "spotlightIndexing.lastIndexedGaiaID",
            ])
            .output();
    }
}

/// 返回本机 `Gemini.app` 的 `Application Support` 目录（`~/Library/Application Support/com.google.GeminiMacOS`）。
pub fn effective_gemini_app_support_dir() -> Option<PathBuf> {
    if let Some(p) = TEST_APP_SUPPORT_DIR.with(|slot| slot.borrow().clone()) {
        return Some(p);
    }
    directories::BaseDirs::new()
        .map(|b| b.home_dir().join("Library/Application Support/com.google.GeminiMacOS"))
}

/// 返回本机 `Gemini.app` 的 `HTTPStorages` Cookie 目录（`~/Library/HTTPStorages/com.google.GeminiMacOS`）。
pub fn effective_gemini_http_storages_dir() -> Option<PathBuf> {
    if let Some(p) = TEST_HTTP_STORAGES_DIR.with(|slot| slot.borrow().clone()) {
        return Some(p);
    }
    directories::BaseDirs::new()
        .map(|b| b.home_dir().join("Library/HTTPStorages/com.google.GeminiMacOS"))
}

/// 返回本机 `Gemini.app` 的 `Caches` 目录（`~/Library/Caches/com.google.GeminiMacOS`）；
/// 仅在切号时清理 `Gemini/<user_alias>/` 会话缓存（如 `ChatInfo2.store*`），绝不触碰 `Logs/` 或 `Updates/`。
pub fn effective_gemini_caches_dir() -> Option<PathBuf> {
    if let Some(p) = TEST_CACHES_DIR.with(|slot| slot.borrow().clone()) {
        return Some(p);
    }
    if is_in_test_sandbox() {
        return None;
    }
    directories::BaseDirs::new()
        .map(|b| b.home_dir().join("Library/Caches/com.google.GeminiMacOS"))
}

/// 返回 Swivox 托管的 `Gemini.app` 多账号原生会话快照根目录（`~/.swivox/plugins/data/gemini/app-sessions`）。
pub fn effective_app_sessions_root() -> PathBuf {
    let acc_path = effective_gemini_accounts_path();
    acc_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("app-sessions")
}

fn sanitize_vault_segment(raw: &str) -> String {
    let filtered: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if filtered.is_empty() {
        "unknown".to_string()
    } else {
        filtered
    }
}

pub fn account_vault_dir(account_id: &str) -> PathBuf {
    effective_app_sessions_root().join(sanitize_vault_segment(account_id))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionVaultMeta {
    pub account_id: String,
    pub captured_at: i64,
    pub auth_aliases: Vec<String>,
    #[serde(default)]
    pub auth_hashes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gaia_id: Option<String>,
}

fn read_vault_meta(vault_dir: &Path) -> Option<SessionVaultMeta> {
    let bytes = std::fs::read(vault_dir.join("meta.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn account_gaia_sub(acc: &GeminiAccount) -> Option<String> {
    extract_jwt_sub(acc.token.id_token.as_deref())
}

fn account_compatible_with_gaia(acc: &GeminiAccount, gaia: Option<&str>) -> bool {
    let Some(live_gaia) = gaia else {
        return true;
    };
    match account_gaia_sub(acc) {
        Some(sub) => sub == live_gaia,
        None => true,
    }
}

/// 校验指定保险库元数据中的 `gaia_id` 与目标账号的 `id_token.sub` 是否一致：
/// 若目标账号具备 Google OAuth `id_token.sub`，则保险库必须携带匹配的 `gaiaId`（缺失 `gaiaId` 的旧版未校验快照视为不可信），
/// 杜绝历史误归属快照在客户端未登录状态下潜伏并在切号时恢复错号。
fn vault_matches_account_identity(vault_dir: &Path, acc: &GeminiAccount) -> bool {
    let Some(expected_sub) = account_gaia_sub(acc) else {
        return true;
    };
    let Some(meta) = read_vault_meta(vault_dir) else {
        return false;
    };
    match meta.gaia_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(vault_gaia) => vault_gaia == expected_sub,
        None => false,
    }
}

/// 返回本机 `Data/<alias>/auth` 最新一次修改距今的秒数（用于判断是否为刚落盘、尚在等待 Spotlight 写 GAIA ID 的新登录）。
fn newest_live_auth_age_secs(app_sup: &Path) -> Option<u64> {
    let now = SystemTime::now();
    let data_dir = app_sup.join("Data");
    let mut min_age: Option<u64> = None;
    for alias in list_authenticated_user_data_aliases(&data_dir) {
        let Ok(meta) = std::fs::metadata(data_dir.join(alias).join("auth")) else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let age = now.duration_since(modified).unwrap_or_default().as_secs();
        min_age = Some(min_age.map_or(age, |cur| cur.min(age)));
    }
    min_age
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPrepareOutcome {
    /// 已从该账号的加密会话快照恢复至 `Gemini.app` 目录，启动后直接处于已登录状态。
    RestoredBoundSession,
    /// 已直接利用本机 `Gemini Safe Storage` 主密钥将 Swivox 原生 OAuth 凭据加密写入 `account_config` + `Data/user1/auth` 并归档，启动即登录目标账号。
    DirectInjectedNativeSession,
    /// 该账号尚未绑定 `Gemini.app` 原生加密会话且当前无法直写，已清空旧号残留以供首次登录自动捕获绑定。
    NeedsInitialAppSignIn,
}

impl SessionPrepareOutcome {
    pub fn is_authenticated(self) -> bool {
        matches!(
            self,
            Self::RestoredBoundSession | Self::DirectInjectedNativeSession
        )
    }
}

fn is_legacy_argo_auth_filename(name: &str) -> bool {
    !name.ends_with(".swivox-tmp") && (name == "account_config" || name.starts_with("auth_"))
}

fn is_user_data_session_filename(name: &str) -> bool {
    !name.ends_with(".swivox-tmp") && name != ".DS_Store"
}

fn is_http_storage_session_filename(name: &str) -> bool {
    !name.ends_with(".swivox-tmp")
        && (name.starts_with("httpstorages.sqlite") || name.ends_with(".binarycookies"))
}

fn is_non_empty_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false)
}

fn sha256_file_hex(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let digest = Sha256::digest(&bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Some(out)
}

/// 扫描 `Data/`（或保险库 `data/`）下包含非空 `auth` 文件的所有用户别名子目录（如 `user1`）。
fn list_authenticated_user_data_aliases(data_dir: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(rd) = std::fs::read_dir(data_dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if is_non_empty_file(&entry.path().join("auth")) {
            out.insert(name);
        }
    }
    out
}

/// 提取传统 `config/` 目录下所有非空的 `auth_<user_alias>` 文件名集合（兼容旧测试/旧布局）。
pub fn extract_argo_auth_aliases(config_dir: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(rd) = std::fs::read_dir(config_dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(ToString::to_string) else {
            continue;
        };
        if name.starts_with("auth_")
            && !name.ends_with(".swivox-tmp")
            && entry.metadata().map(|m| m.len() > 0).unwrap_or(false)
        {
            out.insert(name);
        }
    }
    out
}

/// 判断给定传统 `config/` 目录是否包含有效的已登录账号文件（保留公开函数以兼容现有调用与测试）。
pub fn has_authenticated_argo_config(config_dir: &Path) -> bool {
    is_non_empty_file(&config_dir.join("account_config"))
        && !extract_argo_auth_aliases(config_dir).is_empty()
}

/// 判断一个根目录（本机 `com.google.GeminiMacOS/` 或 Swivox `app-sessions/<id>/`）
/// 是否存在有效的已登录原生会话（优先识别真实布局 `account_config` + `Data/<alias>/auth`，同时兼容旧 `config/` 布局）。
pub fn has_authenticated_session_in_root(root_dir: &Path, data_subdir_name: &str) -> bool {
    if is_non_empty_file(&root_dir.join("account_config"))
        && !list_authenticated_user_data_aliases(&root_dir.join(data_subdir_name)).is_empty()
    {
        return true;
    }
    has_authenticated_argo_config(&root_dir.join("config"))
}

/// 收集指定根目录下所有非空认证密文文件的 SHA-256 指纹集合，用于精确区分多个同名为 `user1` 的账号密文。
fn collect_auth_hashes_in_root(root_dir: &Path, data_subdir_name: &str) -> BTreeSet<String> {
    let mut hashes = BTreeSet::new();
    let data_dir = root_dir.join(data_subdir_name);
    for alias in list_authenticated_user_data_aliases(&data_dir) {
        if let Some(h) = sha256_file_hex(&data_dir.join(alias).join("auth")) {
            hashes.insert(h);
        }
    }
    let cfg_dir = root_dir.join("config");
    for name in extract_argo_auth_aliases(&cfg_dir) {
        if let Some(h) = sha256_file_hex(&cfg_dir.join(name)) {
            hashes.insert(h);
        }
    }
    hashes
}

fn collect_all_aliases_in_root(root_dir: &Path, data_subdir_name: &str) -> BTreeSet<String> {
    let mut aliases = list_authenticated_user_data_aliases(&root_dir.join(data_subdir_name));
    aliases.extend(extract_argo_auth_aliases(&root_dir.join("config")));
    aliases
}

/// 判断本机当前 `Gemini.app` 目录中是否已存在已登录的原生会话。
pub fn live_app_has_authenticated_session() -> bool {
    let Some(app_sup) = effective_gemini_app_support_dir() else {
        return false;
    };
    has_authenticated_session_in_root(&app_sup, "Data")
}

/// 判断指定 Swivox Gemini 账号是否已在本地保险库（或当前挂载目录）中绑定了匹配自身身份的 `Gemini.app` 原生加密会话。
pub fn account_has_bound_app_session(account_id: &str, state: Option<&GeminiPluginState>) -> bool {
    let acc_opt = state.and_then(|st| st.accounts.iter().find(|a| a.id == account_id));
    let vault_dir = account_vault_dir(account_id);
    if has_authenticated_session_in_root(&vault_dir, "data") {
        if let Some(acc) = acc_opt
            && !vault_matches_account_identity(&vault_dir, acc)
        {
            return false;
        }
        return true;
    }
    if let Some(st) = state
        && st.mounted_app_account_id.as_deref() == Some(account_id)
        && live_session_owner_account_id(st).as_deref() == Some(account_id)
    {
        return true;
    }
    false
}

fn copy_filtered_files(
    src_dir: &Path,
    dst_dir: &Path,
    predicate: fn(&str) -> bool,
) -> anyhow::Result<usize> {
    std::fs::create_dir_all(dst_dir)
        .with_context(|| format!("创建会话目录失败: {}", dst_dir.display()))?;

    // 先清理目标目录中满足 predicate 但源目录已不存在的旧文件，避免残留跨账号密文或旧 wal
    if let Ok(existing) = std::fs::read_dir(dst_dir) {
        for entry in existing.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_file() {
                continue;
            }
            if let Some(name) = entry.file_name().to_str()
                && predicate(name)
                && !src_dir.join(name).is_file()
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    if !src_dir.is_dir() {
        return Ok(0);
    }

    let mut copied = 0usize;
    for entry in std::fs::read_dir(src_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if !predicate(name) {
            continue;
        }
        let bytes = std::fs::read(entry.path())?;
        let dst_file = dst_dir.join(name);
        swivox_core::settings::atomic_write(&dst_file, &bytes)
            .with_context(|| format!("写入会话文件失败: {}", dst_file.display()))?;
        copied += 1;
    }
    Ok(copied)
}

fn clear_filtered_files(dir: &Path, predicate: fn(&str) -> bool) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() {
            continue;
        }
        if let Some(name) = entry.file_name().to_str()
            && predicate(name)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn remove_single_level_dir_safely(dir: &Path) {
    if !dir.is_dir() {
        return;
    }
    clear_filtered_files(dir, |_| true);
    let _ = std::fs::remove_dir(dir);
}

fn copy_user_data_aliases(src_data_dir: &Path, dst_data_dir: &Path) -> anyhow::Result<usize> {
    let src_aliases = list_authenticated_user_data_aliases(src_data_dir);
    let dst_existing_aliases = list_authenticated_user_data_aliases(dst_data_dir);

    // 清理目标 Data/ 中不再属于源快照的其他已认证用户目录（绝不触碰 app-settings.store / minichat-settings.store 等全局文件）
    for old_alias in dst_existing_aliases {
        if !src_aliases.contains(&old_alias) {
            remove_single_level_dir_safely(&dst_data_dir.join(&old_alias));
        }
    }

    let mut copied = 0usize;
    for alias in src_aliases {
        let src_user_dir = src_data_dir.join(&alias);
        let dst_user_dir = dst_data_dir.join(&alias);
        copied += copy_filtered_files(&src_user_dir, &dst_user_dir, is_user_data_session_filename)?;
    }
    Ok(copied)
}

fn snapshot_live_into_vault_dir(
    vault_dir: &Path,
    account_id: &str,
    gaia_id: Option<String>,
    include_http_storages: bool,
) -> anyhow::Result<()> {
    let Some(app_sup) = effective_gemini_app_support_dir() else {
        return Ok(());
    };
    if !has_authenticated_session_in_root(&app_sup, "Data") {
        return Ok(());
    }

    std::fs::create_dir_all(vault_dir)
        .with_context(|| format!("创建会话保险库目录失败: {}", vault_dir.display()))?;

    // 1. 真实 Gemini.app 布局：根级 account_config + Data/<alias>/*
    let live_root_cfg = app_sup.join("account_config");
    let live_data_dir = app_sup.join("Data");
    if is_non_empty_file(&live_root_cfg)
        && !list_authenticated_user_data_aliases(&live_data_dir).is_empty()
    {
        let bytes = std::fs::read(&live_root_cfg)?;
        swivox_core::settings::atomic_write(&vault_dir.join("account_config"), &bytes)?;
        copy_user_data_aliases(&live_data_dir, &vault_dir.join("data"))?;
    }

    // 2. 兼容旧布局：config/account_config + config/auth_<alias>
    let live_cfg = app_sup.join("config");
    if has_authenticated_argo_config(&live_cfg) {
        copy_filtered_files(&live_cfg, &vault_dir.join("config"), is_legacy_argo_auth_filename)?;
    }

    // 3. WebView Cookie 存储（HTTPStorages）
    if include_http_storages
        && let Some(live_http) = effective_gemini_http_storages_dir()
        && live_http.is_dir()
    {
        let vault_http = vault_dir.join("httpstorages");
        let _ = copy_filtered_files(&live_http, &vault_http, is_http_storage_session_filename)?;
    }

    let aliases: Vec<String> = collect_all_aliases_in_root(vault_dir, "data")
        .into_iter()
        .collect();
    let hashes: Vec<String> = collect_auth_hashes_in_root(vault_dir, "data")
        .into_iter()
        .collect();
    let existing_gaia = read_vault_meta(vault_dir).and_then(|m| m.gaia_id);
    let meta = SessionVaultMeta {
        account_id: account_id.to_string(),
        captured_at: Utc::now().timestamp(),
        auth_aliases: aliases,
        auth_hashes: hashes,
        gaia_id: gaia_id.or(existing_gaia),
    };
    if let Ok(json_bytes) = serde_json::to_vec_pretty(&meta) {
        let _ = swivox_core::settings::atomic_write(&vault_dir.join("meta.json"), &json_bytes);
    }
    Ok(())
}

/// 根据本机 `Gemini.app` 实时 GAIA ID（最高优先级）、已有保险库认证密文 SHA-256 指纹、
/// 传统唯一别名、`mounted_app_account_id` 与当前激活账号，推断当前已登录会话的真实归属 Swivox 账号 ID。
fn resolve_live_session_owner_id_inner(
    state: &GeminiPluginState,
    app_sup: &Path,
    allow_fresh_gaia_grace_defer: bool,
) -> Option<String> {
    let live_hashes = collect_auth_hashes_in_root(app_sup, "Data");
    let live_legacy_aliases = extract_argo_auth_aliases(&app_sup.join("config"));
    if live_hashes.is_empty() && live_legacy_aliases.is_empty() {
        return None;
    }

    let live_gaia = read_live_gemini_app_gaia_id();

    // 0. 最高优先级：权威 GAIA ID 精确匹配（直接比对 Gemini.app 实时 GAIA ID 与 Swivox 账号 id_token.sub）
    if let Some(ref gaia) = live_gaia {
        if let Some(matched) = state
            .accounts
            .iter()
            .find(|acc| account_gaia_sub(acc).as_deref() == Some(gaia.as_str()))
        {
            return Some(matched.id.clone());
        }
        // 若所有 Swivox 账号都已有明确 GAIA ID 且均不等于当前客户端 GAIA ID，说明客户端登录的是外部 Google 账号，绝不可误归属给已挂载账号
        let any_missing_sub = state.accounts.iter().any(|acc| account_gaia_sub(acc).is_none());
        if !any_missing_sub {
            return None;
        }
    }

    // 1. 精确匹配已有合法保险库中具有相同认证密文 SHA-256 指纹的账号（即便多号同名为 Data/user1/auth 也能精准区分）
    if !live_hashes.is_empty() {
        let mut hash_matches: Vec<String> = state
            .accounts
            .iter()
            .filter(|acc| account_compatible_with_gaia(acc, live_gaia.as_deref()))
            .filter(|acc| {
                let vdir = account_vault_dir(&acc.id);
                if !vault_matches_account_identity(&vdir, acc) {
                    return false;
                }
                let vh = collect_auth_hashes_in_root(&vdir, "data");
                !vh.is_empty() && !vh.is_disjoint(&live_hashes)
            })
            .map(|acc| acc.id.clone())
            .collect();
        if hash_matches.len() == 1 {
            return hash_matches.pop();
        }
        if let Some(ref mounted) = state.mounted_app_account_id
            && hash_matches.iter().any(|id| id == mounted)
        {
            return Some(mounted.clone());
        }
    }

    // 2. 兼容传统 config/auth_<unique_alias> 唯一别名匹配
    if !live_legacy_aliases.is_empty() {
        let mut alias_matches: Vec<String> = state
            .accounts
            .iter()
            .filter(|acc| account_compatible_with_gaia(acc, live_gaia.as_deref()))
            .filter(|acc| {
                let va = extract_argo_auth_aliases(&account_vault_dir(&acc.id).join("config"));
                !va.is_empty() && !va.is_disjoint(&live_legacy_aliases)
            })
            .map(|acc| acc.id.clone())
            .collect();
        if alias_matches.len() == 1 {
            return alias_matches.pop();
        }
        if let Some(ref mounted) = state.mounted_app_account_id
            && alias_matches.iter().any(|id| id == mounted)
        {
            return Some(mounted.clone());
        }
    }

    // 3. macOS 实机新登录宽限：刚落盘 < 12 秒的新密文暂等 SpotlightIndexingService 写出 lastIndexedGaiaID（通常 2~3 秒），
    //    避免用户在浏览器选错 Google 账号时被提前错误归档到目标账号保险库。
    if allow_fresh_gaia_grace_defer
        && cfg!(target_os = "macos")
        && !is_in_test_sandbox()
        && live_gaia.is_none()
        && state.accounts.iter().any(|acc| account_gaia_sub(acc).is_some())
        && newest_live_auth_age_secs(app_sup).is_some_and(|age| age < 12)
    {
        return None;
    }

    // 4. 若 mounted_app_account_id 指向有效且与 live_gaia 不冲突的账号，归属给当前挂载账号
    if let Some(ref mounted) = state.mounted_app_account_id
        && let Some(acc) = state.accounts.iter().find(|a| &a.id == mounted)
        && account_compatible_with_gaia(acc, live_gaia.as_deref())
    {
        return Some(mounted.clone());
    }

    // 5. 首次接管本机已有 Gemini.app 登录态：若从未挂载过且当前激活账号尚无保险库且与 live_gaia 不冲突，则领养至当前激活账号
    if state.mounted_app_account_id.is_none()
        && let Some(ref active) = state.active_account_id
        && let Some(acc) = state.accounts.iter().find(|a| &a.id == active)
        && account_compatible_with_gaia(acc, live_gaia.as_deref())
        && !has_authenticated_session_in_root(&account_vault_dir(active), "data")
    {
        return Some(active.clone());
    }

    None
}

/// 只读推断本机当前已登录的 `Gemini.app` 真实归属的 Swivox 账号 ID（供界面状态卡片与诊断提示展示）。
pub fn live_session_owner_account_id(state: &GeminiPluginState) -> Option<String> {
    let app_sup = effective_gemini_app_support_dir()?;
    if !has_authenticated_session_in_root(&app_sup, "Data") {
        return None;
    }
    resolve_live_session_owner_id_inner(state, &app_sup, true)
}

/// 清理保险库中与账号自身 `id_token.sub` 冲突的误归属快照；若同时提供了已确认归属的 `confirmed_owner`，
/// 一并清理其他账号下误存了相同 `gaia_id` 或相同加密 `auth` SHA-256 指纹的重复副本（自动自愈历史错绑）。
fn reconcile_misattributed_vaults(
    state: &GeminiPluginState,
    confirmed_owner_id: Option<&str>,
    confirmed_gaia: Option<&str>,
    confirmed_hashes: &BTreeSet<String>,
) {
    for acc in &state.accounts {
        let vdir = account_vault_dir(&acc.id);
        if !vdir.is_dir() {
            continue;
        }
        // 1. 任何保险库的 meta.gaia_id 若与所属账号自身 id_token.sub 冲突，立即清理
        if !vault_matches_account_identity(&vdir, acc) {
            remove_vault_dir_contents(&vdir);
            continue;
        }
        // 2. 若已确定当前 live 会话归属 confirmed_owner_id，清理其他账号下持有同一 GAIA 或同一密文指纹的误归属保险库
        if let Some(owner_id) = confirmed_owner_id
            && acc.id != owner_id
        {
            let other_meta_gaia = read_vault_meta(&vdir).and_then(|m| m.gaia_id);
            let same_gaia = confirmed_gaia.is_some() && other_meta_gaia.as_deref() == confirmed_gaia;
            let other_hashes = collect_auth_hashes_in_root(&vdir, "data");
            let same_hash = !confirmed_hashes.is_empty() && !other_hashes.is_disjoint(confirmed_hashes);
            if same_gaia || same_hash {
                remove_vault_dir_contents(&vdir);
            }
        }
    }
}

fn sync_live_session_to_vault_inner(
    state: &mut GeminiPluginState,
    include_http_storages: bool,
    allow_fresh_gaia_grace_defer: bool,
) -> bool {
    let Some(app_sup) = effective_gemini_app_support_dir() else {
        reconcile_misattributed_vaults(state, None, None, &BTreeSet::new());
        return false;
    };
    if !has_authenticated_session_in_root(&app_sup, "Data") {
        reconcile_misattributed_vaults(state, None, None, &BTreeSet::new());
        return false;
    }

    let live_gaia = read_live_gemini_app_gaia_id();
    let live_hashes = collect_auth_hashes_in_root(&app_sup, "Data");

    if let Some(owner_id) =
        resolve_live_session_owner_id_inner(state, &app_sup, allow_fresh_gaia_grace_defer)
    {
        let owner_sub = state
            .accounts
            .iter()
            .find(|a| a.id == owner_id)
            .and_then(account_gaia_sub);
        let effective_gaia = live_gaia.clone().or(owner_sub);
        let vault_dir = account_vault_dir(&owner_id);
        let _ = snapshot_live_into_vault_dir(
            &vault_dir,
            &owner_id,
            effective_gaia.clone(),
            include_http_storages,
        );
        reconcile_misattributed_vaults(
            state,
            Some(&owner_id),
            effective_gaia.as_deref(),
            &live_hashes,
        );
        if state.mounted_app_account_id.as_deref() != Some(owner_id.as_str()) {
            state.mounted_app_account_id = Some(owner_id);
            return true;
        }
        return false;
    }

    reconcile_misattributed_vaults(state, None, None, &BTreeSet::new());

    // 若明确读取到了与所有 Swivox 账号均不匹配的外部 GAIA ID，备份到 _unassigned 并解除错误的 mounted_app_account_id
    if live_gaia.is_some() {
        let unassigned_dir = effective_app_sessions_root().join("_unassigned");
        let _ = snapshot_live_into_vault_dir(
            &unassigned_dir,
            "_unassigned",
            live_gaia.clone(),
            include_http_storages,
        );
        if let Some(ref mounted) = state.mounted_app_account_id {
            let still_compatible = state
                .accounts
                .iter()
                .find(|a| &a.id == mounted)
                .is_some_and(|a| account_compatible_with_gaia(a, live_gaia.as_deref()));
            if !still_compatible {
                state.mounted_app_account_id = None;
                return true;
            }
        }
    } else if !allow_fresh_gaia_grace_defer {
        // 客户端已停止且确实无法归属：兜底保护备份到 _unassigned，绝不丢弃任何已登录会话
        let unassigned_dir = effective_app_sessions_root().join("_unassigned");
        let _ = snapshot_live_into_vault_dir(
            &unassigned_dir,
            "_unassigned",
            None,
            include_http_storages,
        );
    }
    false
}

/// 非破坏性地将本机已登录的 `Gemini.app` 原生会话同步备份至对应账号的保险库，并自动自愈历史误归属快照。
/// 返回 `true` 表示 `state.mounted_app_account_id` 发生了更新（调用方应持久化 `state`）。
pub fn sync_live_session_to_vault_non_destructive(
    state: &mut GeminiPluginState,
    include_http_storages: bool,
) -> bool {
    sync_live_session_to_vault_inner(state, include_http_storages, true)
}

/// 清空本机 `Gemini.app` 实时登录目录（根级 `account_config`、`Data/<user_alias>/` 认证用户目录、
/// 传统 `config/` 认证文件、`HTTPStorages/` Cookie 与 `spotlightIndexing.lastIndexedGaiaID`），
/// 不触碰全局应用设置，也不归档到保险库。
pub fn clear_live_gemini_app_session_files() {
    if let Some(app_sup) = effective_gemini_app_support_dir() {
        let root_cfg = app_sup.join("account_config");
        if root_cfg.is_file() {
            let _ = std::fs::remove_file(root_cfg);
        }
        let data_dir = app_sup.join("Data");
        for alias in list_authenticated_user_data_aliases(&data_dir) {
            remove_single_level_dir_safely(&data_dir.join(&alias));
        }
        clear_filtered_files(&app_sup.join("config"), is_legacy_argo_auth_filename);
    }
    if let Some(live_http) = effective_gemini_http_storages_dir() {
        clear_filtered_files(&live_http, is_http_storage_session_filename);
    }
    // 清理按用户别名隔离的会话缓存（如 Caches/com.google.GeminiMacOS/Gemini/user1/ChatInfo2.store*），
    // 防止同别名 `user1` 切号后残留上一账号的聊天列表缓存或触发 ChatInfoCache 归属校验冲突。
    if let Some(caches_dir) = effective_gemini_caches_dir() {
        let per_user_cache_root = caches_dir.join("Gemini");
        if let Ok(rd) = std::fs::read_dir(&per_user_cache_root) {
            for entry in rd.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if !ft.is_dir() {
                    continue;
                }
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|n| !n.starts_with('.'))
                {
                    remove_single_level_dir_safely(&entry.path());
                }
            }
        }
    }
    clear_live_gemini_app_gaia_id();
}

/// 尝试直接利用本机 `Gemini Safe Storage / Gemini Keys` 主密钥，将 Swivox 已授权的原生 OAuth 凭据
/// 加密写入 `~/Library/Application Support/com.google.GeminiMacOS/account_config` 与 `Data/user1/auth`，
/// 并同步归档到 `app-sessions/<account_id>/`（含 GAIA ID 标记），实现零浏览器重登的一键直切。
fn try_direct_inject_native_gemini_session(
    app_sup: &Path,
    acc: &GeminiAccount,
    allow_keychain_prompt: bool,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        acc.is_native_gemini_oauth(),
        "账号未使用 Gemini.app 原生 OAuth 客户端凭据"
    );
    let rt = acc.token.refresh_token.trim();
    anyhow::ensure!(!rt.is_empty(), "账号缺少 refresh_token");
    let gaia_id = account_gaia_sub(acc).context("账号缺少 id_token.sub (GAIA ID)")?;

    let creds_key = crate::argo_crypt::load_argo_credentials_key(allow_keychain_prompt)?;
    let stored_input = crate::argo_crypt::ArgoStoredCredentialInput::native_gemini_default(
        gaia_id.clone(),
        acc.email.clone(),
        rt.to_string(),
        acc.token.id_token.clone(),
        acc.name.clone(),
    );
    let plaintext = crate::argo_crypt::encode_stored_credential_data(&stored_input)?;
    let nonce = crate::argo_crypt::random_gcm_nonce();
    let auth_container =
        crate::argo_crypt::encrypt_argo_credentials_container(&creds_key, &nonce, &plaintext)?;
    let account_cfg_bytes = crate::argo_crypt::encode_account_manager_config(
        crate::argo_crypt::DEFAULT_ARGO_USER_ALIAS,
        crate::argo_crypt::CREDENTIAL_CONTEXT_PROD,
    );

    // 先彻底清空旧账号残留文件、旧 Cookie 与旧 GAIA 标记，再原子写入新账号原生凭据
    clear_live_gemini_app_session_files();

    let user_dir = app_sup
        .join("Data")
        .join(crate::argo_crypt::DEFAULT_ARGO_USER_ALIAS);
    std::fs::create_dir_all(&user_dir)
        .with_context(|| format!("创建 Gemini 账号数据目录失败: {}", user_dir.display()))?;
    swivox_core::settings::atomic_write(&app_sup.join("account_config"), &account_cfg_bytes)
        .context("写入 Gemini account_config 失败")?;
    swivox_core::settings::atomic_write(&user_dir.join("auth"), &auth_container)
        .context("写入 Gemini Data/user1/auth 加密凭据失败")?;

    // 同步归档到该账号的保险库，后续同号热切完全无需再次读取钥匙串
    let vault_dir = account_vault_dir(&acc.id);
    let _ = snapshot_live_into_vault_dir(&vault_dir, &acc.id, Some(gaia_id), false);
    Ok(())
}

/// 在 `Gemini.app` **已停止**的前提下，为目标账号挂载（优先恢复已验证保险库，其次钥匙串直写原生加密凭据，
/// 最终兜底清空准备首次登录）原生客户端会话目录，并返回 `(结果枚举, 可选回退原因说明)`。
pub fn prepare_live_session_for_stopped_app_with_note(
    state: &mut GeminiPluginState,
    target_account_id: &str,
    allow_keychain_prompt: bool,
) -> anyhow::Result<(SessionPrepareOutcome, Option<String>)> {
    let _ = sync_live_session_to_vault_inner(state, true, false);

    let Some(app_sup) = effective_gemini_app_support_dir() else {
        state.mounted_app_account_id = Some(target_account_id.to_string());
        return Ok((SessionPrepareOutcome::NeedsInitialAppSignIn, None));
    };
    let live_http = effective_gemini_http_storages_dir();
    let target_vault = account_vault_dir(target_account_id);
    let target_acc = state
        .accounts
        .iter()
        .find(|a| a.id == target_account_id)
        .cloned();

    // 恢复前再次核验目标保险库的 GAIA 身份，绝不把损坏或错绑的快照恢复给目标账号
    if let Some(ref acc) = target_acc
        && target_vault.is_dir()
        && !vault_matches_account_identity(&target_vault, acc)
    {
        remove_vault_dir_contents(&target_vault);
    }

    if has_authenticated_session_in_root(&target_vault, "data") {
        // 先清空当前 live 会话残留与旧 GAIA 标记，再原子恢复目标账号快照（防止两号不同别名或新旧布局混叠）
        clear_live_gemini_app_session_files();

        let vault_root_cfg = target_vault.join("account_config");
        let vault_data_dir = target_vault.join("data");
        if is_non_empty_file(&vault_root_cfg)
            && !list_authenticated_user_data_aliases(&vault_data_dir).is_empty()
        {
            std::fs::create_dir_all(&app_sup)
                .with_context(|| format!("创建 Gemini 支持目录失败: {}", app_sup.display()))?;
            let bytes = std::fs::read(&vault_root_cfg)?;
            swivox_core::settings::atomic_write(&app_sup.join("account_config"), &bytes)?;
            copy_user_data_aliases(&vault_data_dir, &app_sup.join("Data"))?;
        }

        let target_vault_cfg = target_vault.join("config");
        if has_authenticated_argo_config(&target_vault_cfg) {
            copy_filtered_files(
                &target_vault_cfg,
                &app_sup.join("config"),
                is_legacy_argo_auth_filename,
            )?;
        }

        if let Some(ref http_dir) = live_http {
            let target_vault_http = target_vault.join("httpstorages");
            if target_vault_http.is_dir() {
                copy_filtered_files(
                    &target_vault_http,
                    http_dir,
                    is_http_storage_session_filename,
                )?;
            } else {
                clear_filtered_files(http_dir, is_http_storage_session_filename);
            }
        }
        state.mounted_app_account_id = Some(target_account_id.to_string());
        return Ok((SessionPrepareOutcome::RestoredBoundSession, None));
    }

    // 保险库尚未绑定该账号时，优先尝试利用本机 Gemini Safe Storage 密钥直接加密写入原生凭据，实现免二次登录直切
    let mut fallback_note = None;
    if let Some(ref acc) = target_acc {
        match try_direct_inject_native_gemini_session(&app_sup, acc, allow_keychain_prompt) {
            Ok(()) => {
                state.mounted_app_account_id = Some(target_account_id.to_string());
                return Ok((SessionPrepareOutcome::DirectInjectedNativeSession, None));
            }
            Err(err) => {
                let msg = err.to_string();
                if msg.contains("取消") || msg.contains("拒绝") || msg.contains("未解锁") {
                    fallback_note = Some(msg);
                }
            }
        }
    }

    clear_live_gemini_app_session_files();
    state.mounted_app_account_id = Some(target_account_id.to_string());
    Ok((SessionPrepareOutcome::NeedsInitialAppSignIn, fallback_note))
}

/// 在 `Gemini.app` **已停止**的前提下，为目标账号挂载原生客户端会话目录（兼容旧调用签名）。
pub fn prepare_live_session_for_stopped_app(
    state: &mut GeminiPluginState,
    target_account_id: &str,
) -> anyhow::Result<SessionPrepareOutcome> {
    let (outcome, _) =
        prepare_live_session_for_stopped_app_with_note(state, target_account_id, true)?;
    Ok(outcome)
}

fn remove_vault_dir_contents(vault_dir: &Path) {
    if !vault_dir.is_dir() {
        return;
    }
    let root_cfg = vault_dir.join("account_config");
    if root_cfg.is_file() {
        let _ = std::fs::remove_file(root_cfg);
    }
    let data_dir = vault_dir.join("data");
    if let Ok(rd) = std::fs::read_dir(&data_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                remove_single_level_dir_safely(&p);
            } else if p.is_file() {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    let _ = std::fs::remove_dir(&data_dir);
    remove_single_level_dir_safely(&vault_dir.join("config"));
    remove_single_level_dir_safely(&vault_dir.join("httpstorages"));
    let _ = std::fs::remove_file(vault_dir.join("meta.json"));
    let _ = std::fs::remove_dir(vault_dir);
}

/// 删除单个账号时同步清理其在 Swivox 本地保险库中的快照文件（不触碰本机当前运行中的 `Gemini.app` 目录）。
pub fn remove_account_session_vault(account_id: &str) {
    let vault_dir = account_vault_dir(account_id);
    remove_vault_dir_contents(&vault_dir);
}

/// 卸载插件并勾选“彻底清理本地数据”时清理所有保险库快照文件。
pub fn purge_all_session_vaults(root: &Path) {
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            remove_vault_dir_contents(&path);
        }
    }
    let _ = std::fs::remove_dir(root);
}

/// 后台监听首次客户端登录：当用户在 `Gemini.app` 弹窗中点击一次「登录」并完成浏览器回调后，
/// `Argo` 会在 1 秒内写出加密的 `account_config` + `Data/<user_alias>/auth`，随后 2~3 秒内
/// `SpotlightIndexingService` 写出真实登录账号的 `lastIndexedGaiaID`。
/// 本观察器等待 GAIA ID 落盘（最长 12 秒宽限）后再归档核验，杜绝选错 Google 账号时污染目标保险库。
pub fn spawn_post_launch_session_watcher(target_account_id: String) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async move {
        for _ in 0..300 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let state_now = crate::accounts::load_gemini_state();
            if state_now.mounted_app_account_id.as_deref() != Some(target_account_id.as_str()) {
                return;
            }
            if live_app_has_authenticated_session() {
                // 等待 Argo 完成 Cookie 交换与 SpotlightIndexingService 写出 lastIndexedGaiaID（通常 2~3 秒）
                for _ in 0..24 {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    if read_live_gemini_app_gaia_id().is_some() {
                        tokio::time::sleep(Duration::from_millis(400)).await;
                        break;
                    }
                }
                crate::accounts::capture_live_gemini_app_session_now(true);
                return;
            }
        }
    });
}
