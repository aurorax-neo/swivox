//! Gemini 原生客户端多 Google 账号 OAuth PKCE、独立 5h/7d 配额刷新、原生加密会话热切、账号弹窗编辑、多选导出与 `~/.gemini/` Code Mode 凭据同步。
//!
//! 隔离持久化于 `~/.swivox/plugins/gemini/accounts.json`（与 Antigravity 账号池物理隔离）。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use swivox_core::antigravity::{
    AntigravityOAuthStartResponse, AntigravityTokenData, DotGeminiCredentialWriteInput,
    TOKEN_REFRESH_SKEW_SECONDS, oauth::GoogleUserInfo, oauth::fetch_google_userinfo,
    write_dot_gemini_credential_files_in,
};
use uuid::Uuid;

use crate::oauth::{
    GEMINI_MACOS_CLIENT_KEY, NativeGeminiExchangedTokens, cancel_native_gemini_oauth,
    complete_native_gemini_manual_callback, refresh_native_gemini_access_token,
    start_native_gemini_oauth_with_hint, wait_native_gemini_oauth_callback,
};
use crate::process::{
    GeminiLaunchOutcome, discover_gemini_installation, launch_gemini_app,
    resolve_gemini_launch_proxy, stop_gemini_app, validate_proxy_url,
};
use crate::proxy_bridge::{
    ProxyBridgeStartOutcome, ensure_proxy_bridge_for_gemini, inspect_proxy_bridge_status,
    stop_managed_proxy_bridge,
};
use crate::quota::{
    GeminiQuotaSnapshot, deserialize_optional_gemini_quota, fetch_native_gemini_quota,
};
use crate::session_vault::{
    SessionPrepareOutcome, account_has_bound_app_session, clear_live_gemini_app_session_files,
    extract_jwt_sub, live_app_has_authenticated_session, live_session_owner_account_id,
    prepare_live_session_for_stopped_app_with_note, remove_account_session_vault,
    spawn_post_launch_session_watcher, sync_live_session_to_vault_non_destructive,
};

static GEMINI_STATE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static RUNTIME_GEMINI_DIRS: OnceLock<Mutex<Option<(PathBuf, PathBuf)>>> = OnceLock::new();
static RUNTIME_GEMINI_PLUGIN_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

fn state_lock() -> &'static Mutex<()> {
    GEMINI_STATE_LOCK.get_or_init(|| Mutex::new(()))
}

fn lock_state() -> std::sync::MutexGuard<'static, ()> {
    state_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn runtime_dirs_slot() -> &'static Mutex<Option<(PathBuf, PathBuf)>> {
    RUNTIME_GEMINI_DIRS.get_or_init(|| Mutex::new(None))
}

fn runtime_plugin_dir_slot() -> &'static Mutex<Option<PathBuf>> {
    RUNTIME_GEMINI_PLUGIN_DIR.get_or_init(|| Mutex::new(None))
}

/// 绑定独立插件子进程的数据目录（`~/.swivox/plugins/data/gemini`）与状态根目录（`~/.swivox`），
/// 首次访问时自动无损迁移旧版 `~/.swivox/plugins/gemini/accounts.json` 凭据文件。
pub fn bind_runtime_data_dirs(data_dir: &Path, swivox_dir: &Path) {
    if data_dir.as_os_str().is_empty() {
        return;
    }
    let _ = std::fs::create_dir_all(data_dir);
    let target_accounts = data_dir.join("accounts.json");
    let target_has_accounts = std::fs::read(&target_accounts)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("accounts").and_then(Value::as_array).map(|a| !a.is_empty()))
        .unwrap_or(false);
    if !target_has_accounts {
        let legacy_accounts = if !swivox_dir.as_os_str().is_empty() {
            swivox_dir.join("plugins/gemini/accounts.json")
        } else {
            swivox_core::paths::default_gemini_plugin_accounts_path()
        };
        if legacy_accounts.is_file()
            && let Ok(bytes) = std::fs::read(&legacy_accounts)
            && serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| v.get("accounts").and_then(Value::as_array).map(|a| !a.is_empty()))
                .unwrap_or(false)
        {
            let _ = swivox_core::settings::atomic_write_private(&target_accounts, &bytes);
        }
    }
    let mut guard = runtime_dirs_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some((data_dir.to_path_buf(), swivox_dir.to_path_buf()));
}

pub fn current_runtime_data_dir() -> Option<PathBuf> {
    runtime_dirs_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(|(d, _)| d.clone())
}

/// 绑定独立插件子进程的安装根目录（`~/.swivox/plugins/installed/gemini`），
/// 供 Windows / Linux 运行时优先加载随插件包分发的 `runtime/proxybridge/` 内置免外挂引擎。
pub fn bind_runtime_plugin_dir(plugin_dir: &Path) {
    if plugin_dir.as_os_str().is_empty() {
        return;
    }
    let mut guard = runtime_plugin_dir_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(plugin_dir.to_path_buf());
}

pub fn current_runtime_plugin_dir() -> Option<PathBuf> {
    if let Some(p) = TEST_PLUGIN_DIR.with(|slot| slot.borrow().clone()) {
        return Some(p);
    }
    runtime_plugin_dir_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

thread_local! {
    static TEST_ACCOUNTS_PATH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    static TEST_DOT_GEMINI_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    static TEST_PLUGIN_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
pub fn set_gemini_accounts_path_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_ACCOUNTS_PATH.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

#[doc(hidden)]
pub fn set_dot_gemini_dir_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_DOT_GEMINI_DIR.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

#[doc(hidden)]
pub fn set_gemini_plugin_dir_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_PLUGIN_DIR.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

#[doc(hidden)]
pub fn is_gemini_plugin_dir_overridden_for_tests() -> bool {
    TEST_PLUGIN_DIR.with(|slot| slot.borrow().is_some())
}

fn is_test_thread_override_active() -> bool {
    TEST_ACCOUNTS_PATH.with(|slot| slot.borrow().is_some())
        || crate::session_vault::is_in_test_sandbox()
}

pub fn effective_gemini_accounts_path() -> PathBuf {
    if let Some(p) = TEST_ACCOUNTS_PATH.with(|slot| slot.borrow().clone()) {
        return p;
    }
    if let Some(data_dir) = current_runtime_data_dir() {
        return data_dir.join("accounts.json");
    }
    let new_data_path = swivox_core::paths::default_plugin_data_dir("gemini").join("accounts.json");
    if new_data_path.is_file() {
        return new_data_path;
    }
    swivox_core::paths::default_gemini_plugin_accounts_path()
}

pub fn effective_dot_gemini_dir() -> PathBuf {
    if let Some(p) = TEST_DOT_GEMINI_DIR.with(|slot| slot.borrow().clone()) {
        return p;
    }
    swivox_core::paths::default_user_dot_gemini_dir()
}

fn default_proxy_mode() -> String {
    "inherit".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiAccount {
    pub id: String,
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub token: AntigravityTokenData,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_optional_gemini_quota"
    )]
    pub quota: Option<GeminiQuotaSnapshot>,
    #[serde(default = "default_proxy_mode")]
    pub proxy_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_proxy_url: Option<String>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub last_used: i64,
}

impl GeminiAccount {
    /// 判断该账号是否已使用 `Gemini.app` 原生 OAuth 客户端（`839509190550-...`）签发凭据。
    pub fn is_native_gemini_oauth(&self) -> bool {
        self.token
            .oauth_client_key
            .trim()
            .eq_ignore_ascii_case(GEMINI_MACOS_CLIENT_KEY)
    }
}

fn default_proxy_bridge_mode() -> String {
    "auto".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiPluginState {
    #[serde(default)]
    pub active_account_id: Option<String>,
    /// 当前已挂载到 `~/Library/Application Support/com.google.GeminiMacOS/config/` 的账号 ID。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mounted_app_account_id: Option<String>,
    #[serde(default)]
    pub accounts: Vec<GeminiAccount>,
    #[serde(default)]
    pub custom_app_path: String,
    #[serde(default = "default_proxy_mode")]
    pub launch_proxy_mode: String,
    #[serde(default)]
    pub launch_proxy_url: String,
    /// 免 TUN 按进程透明代理（`ProxyBridge`）联动模式：`"auto"`（检测到已安装则自动启停）| `"enabled"`（强制要求）| `"disabled"`（关闭）
    #[serde(default = "default_proxy_bridge_mode")]
    pub proxy_bridge_mode: String,
    /// macOS `ProxyBridge` 是否启用 DNS 代理配合 `sendDomain` 防 DNS 污染（默认 `true`）。
    #[serde(default = "default_true")]
    pub proxy_bridge_dns_enabled: bool,
    /// 禁止 Gemini 客户端注册开机自启动与后台登录项守护（开启后自动锁止客户端偏好并注销系统登录项）。
    #[serde(default)]
    pub disable_gemini_autostart: bool,
}

impl Default for GeminiPluginState {
    fn default() -> Self {
        Self {
            active_account_id: None,
            mounted_app_account_id: None,
            accounts: Vec::new(),
            custom_app_path: String::new(),
            launch_proxy_mode: default_proxy_mode(),
            launch_proxy_url: String::new(),
            proxy_bridge_mode: default_proxy_bridge_mode(),
            proxy_bridge_dns_enabled: true,
            disable_gemini_autostart: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiAccountEditInput {
    pub account_id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default = "default_proxy_mode")]
    pub proxy_mode: String,
    #[serde(default)]
    pub egress_proxy_url: Option<String>,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiSwitchOutcome {
    pub account: GeminiAccount,
    pub synced_dot_gemini_dir: String,
    pub restarted_app: bool,
    pub app_session_restored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_applied: Option<String>,
    pub main_window_sso_note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedGeminiAccountItem {
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub refresh_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default = "default_client_key")]
    pub oauth_client_key: String,
    #[serde(default = "default_proxy_mode")]
    pub proxy_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_proxy_url: Option<String>,
}

fn default_client_key() -> String {
    GEMINI_MACOS_CLIENT_KEY.to_string()
}

pub fn load_gemini_state() -> GeminiPluginState {
    let _guard = lock_state();
    load_state_unlocked()
}

fn load_state_unlocked() -> GeminiPluginState {
    let path = effective_gemini_accounts_path();
    if !path.is_file() {
        return GeminiPluginState::default();
    }
    swivox_core::settings::load_json_state_or_quarantine(&path)
}

pub fn save_gemini_state(state: &GeminiPluginState) -> anyhow::Result<()> {
    let _guard = lock_state();
    save_state_unlocked(state)
}

fn save_state_unlocked(state: &GeminiPluginState) -> anyhow::Result<()> {
    let path = effective_gemini_accounts_path();
    let json = serde_json::to_string_pretty(state)?;
    swivox_core::settings::atomic_write_private(&path, json.as_bytes())
        .with_context(|| format!("保存 Gemini 账号状态失败: {}", path.display()))
}

pub(crate) fn resolve_account_explicit_proxy(
    account: Option<&GeminiAccount>,
) -> anyhow::Result<Option<String>> {
    if let Some(acc) = account {
        let trimmed_acc_mode = acc.proxy_mode.trim();
        match trimmed_acc_mode.to_ascii_lowercase().as_str() {
            "direct" => return Ok(Some("direct".to_string())),
            "custom" => {
                if let Some(url) = acc
                    .egress_proxy_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Ok(Some(validate_proxy_url(url)?));
                }
            }
            _ if trimmed_acc_mode.starts_with("node:") => {
                let cfg = swivox_core::network_proxies::load_network_proxy_config();
                if let Some(node) = cfg.find_node(trimmed_acc_mode) {
                    return Ok(Some(validate_proxy_url(&node.url)?));
                }
            }
            _ => {}
        }
    }
    Ok(None)
}

pub fn effective_proxy_for_gemini_account(
    account: Option<&GeminiAccount>,
    state: &GeminiPluginState,
) -> anyhow::Result<Option<String>> {
    if let Some(acc_proxy) = resolve_account_explicit_proxy(account)? {
        return Ok(Some(acc_proxy));
    }
    resolve_gemini_launch_proxy(&state.launch_proxy_mode, &state.launch_proxy_url, None)
}

/// 解析 Gemini 独立额度刷新与点灯人轮询使用的出口代理（单号专属代理 > `gemini_ignition` 额度监控代理槽位 > 客户端启动代理）。
pub fn effective_quota_proxy_for_gemini_account(
    account: Option<&GeminiAccount>,
    state: &GeminiPluginState,
) -> anyhow::Result<Option<String>> {
    if let Some(acc_proxy) = resolve_account_explicit_proxy(account)? {
        return Ok(Some(acc_proxy));
    }
    if let Some(ignition_spec) =
        swivox_core::network_proxies::resolve_client_proxy_spec("gemini_ignition")
    {
        return Ok(Some(validate_proxy_url(&ignition_spec)?));
    }
    resolve_gemini_launch_proxy(&state.launch_proxy_mode, &state.launch_proxy_url, None)
}

fn upsert_account_unlocked(
    state: &mut GeminiPluginState,
    email: String,
    name: Option<String>,
    token: AntigravityTokenData,
    quota: Option<GeminiQuotaSnapshot>,
) -> GeminiAccount {
    let now = Utc::now().timestamp();
    let clean_email = email.trim().to_string();
    if let Some(existing) = state
        .accounts
        .iter_mut()
        .find(|a| a.email.eq_ignore_ascii_case(&clean_email))
    {
        let was_native = existing.is_native_gemini_oauth();
        let refresh_token_changed =
            existing.token.refresh_token.trim() != token.refresh_token.trim();
        let prev_pid = existing.token.project_id.clone();
        let existing_id = existing.id.clone();
        existing.email = clean_email;
        if let Some(n) = name.filter(|s| !s.trim().is_empty()) {
            existing.name = Some(n);
        }
        existing.token = token;
        if existing.token.project_id.is_none() {
            existing.token.project_id = prev_pid;
        }
        if quota.is_some() || !was_native {
            existing.quota = quota;
        }
        existing.disabled = false;
        existing.disabled_reason = None;
        existing.last_used = now;
        let saved = existing.clone();
        // 重新授权或更换 refresh_token 时必须清除旧版会话保险库（避免继续恢复旧非 FST 或已吊销的加密 auth）
        if refresh_token_changed || !was_native {
            remove_account_session_vault(&existing_id);
            if state.mounted_app_account_id.as_deref() == Some(existing_id.as_str()) {
                state.mounted_app_account_id = None;
            }
        }
        if state.active_account_id.is_none() {
            state.active_account_id = Some(existing_id);
        }
        return saved;
    }

    let id = Uuid::new_v4().to_string();
    let acc = GeminiAccount {
        id: id.clone(),
        email: clean_email,
        name: name.filter(|s| !s.trim().is_empty()),
        label: None,
        token,
        quota,
        proxy_mode: "inherit".to_string(),
        egress_proxy_url: None,
        disabled: false,
        disabled_reason: None,
        created_at: now,
        last_used: now,
    };
    if state.active_account_id.is_none() {
        state.active_account_id = Some(id);
    }
    state.accounts.push(acc.clone());
    acc
}

/// 启动 `Gemini.app` 原生 Google OAuth PKCE (`S256`) 登录或指定账号重新授权（自动透传 `login_hint`）。
pub async fn start_gemini_oauth(
    _client_key: Option<&str>,
    reauth_account_id: Option<&str>,
) -> anyhow::Result<AntigravityOAuthStartResponse> {
    let state = load_gemini_state();
    let target_acc = reauth_account_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|id| state.accounts.iter().find(|a| a.id == id));
    let login_hint = target_acc.map(|a| a.email.as_str());
    start_native_gemini_oauth_with_hint(login_hint).await
}

async fn finalize_oauth_exchange(
    tokens: NativeGeminiExchangedTokens,
    user: GoogleUserInfo,
) -> anyhow::Result<GeminiAccount> {
    let state_snapshot = load_gemini_state();
    let existing = state_snapshot
        .accounts
        .iter()
        .find(|a| a.email.eq_ignore_ascii_case(&user.email));
    let proxy = effective_quota_proxy_for_gemini_account(existing, &state_snapshot).unwrap_or(None);
    let quota = fetch_native_gemini_quota(&tokens.access_token, proxy.as_deref())
        .await
        .ok();
    let project_id = existing.and_then(|a| a.token.project_id.clone());
    let token = AntigravityTokenData {
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        expiry_timestamp: tokens.expiry_timestamp,
        id_token: tokens.id_token,
        project_id,
        oauth_client_key: GEMINI_MACOS_CLIENT_KEY.to_string(),
        is_gcp_tos: false,
    };

    let (saved, is_active) = {
        let _guard = lock_state();
        let mut state = load_state_unlocked();
        let saved = upsert_account_unlocked(
            &mut state,
            user.email.clone(),
            user.display_name(),
            token,
            quota,
        );
        save_state_unlocked(&state)?;
        let is_active = state.active_account_id.as_deref() == Some(saved.id.as_str());
        (saved, is_active)
    };
    if is_active {
        let _ = sync_account_to_dot_gemini_files(&saved);
    }
    Ok(saved)
}

pub async fn complete_gemini_oauth_wait(
    login_id: &str,
    target_account_id: Option<&str>,
) -> anyhow::Result<GeminiAccount> {
    let state = load_gemini_state();
    let target_acc = target_account_id.and_then(|id| state.accounts.iter().find(|a| a.id == id));
    let proxy = effective_proxy_for_gemini_account(target_acc, &state).unwrap_or(None);
    let (tokens, user) = wait_native_gemini_oauth_callback(login_id, proxy.as_deref()).await?;
    finalize_oauth_exchange(tokens, user).await
}

pub async fn complete_gemini_oauth_manual(
    callback_url_or_code: &str,
    target_account_id: Option<&str>,
) -> anyhow::Result<GeminiAccount> {
    let state = load_gemini_state();
    let target_acc = target_account_id.and_then(|id| state.accounts.iter().find(|a| a.id == id));
    let proxy = effective_proxy_for_gemini_account(target_acc, &state).unwrap_or(None);
    let (tokens, user) =
        complete_native_gemini_manual_callback(callback_url_or_code, proxy.as_deref()).await?;
    finalize_oauth_exchange(tokens, user).await
}

pub fn cancel_gemini_oauth() {
    cancel_native_gemini_oauth();
}

async fn import_single_refresh_token(
    refresh_token: &str,
    hint_email: Option<&str>,
    hint_project_id: Option<&str>,
) -> anyhow::Result<GeminiAccount> {
    let rt = refresh_token.trim();
    if rt.is_empty() {
        bail!("refresh_token 不能为空");
    }
    let state_snapshot = load_gemini_state();
    let proxy = effective_quota_proxy_for_gemini_account(None, &state_snapshot).unwrap_or(None);
    let refreshed = refresh_native_gemini_access_token(rt, proxy.as_deref()).await?;

    let email = match hint_email.map(str::trim).filter(|s| !s.is_empty()) {
        Some(e) => e.to_string(),
        None => {
            fetch_google_userinfo(&refreshed.access_token, proxy.as_deref())
                .await?
                .email
        }
    };
    let quota = fetch_native_gemini_quota(&refreshed.access_token, proxy.as_deref())
        .await
        .ok();

    let token = AntigravityTokenData {
        access_token: refreshed.access_token,
        refresh_token: refreshed.refresh_token,
        expiry_timestamp: refreshed.expiry_timestamp,
        id_token: refreshed.id_token,
        project_id: hint_project_id.map(ToString::to_string),
        oauth_client_key: GEMINI_MACOS_CLIENT_KEY.to_string(),
        is_gcp_tos: false,
    };

    let _guard = lock_state();
    let mut state = load_state_unlocked();
    let saved = upsert_account_unlocked(&mut state, email, None, token, quota);
    save_state_unlocked(&state)?;
    Ok(saved)
}

/// 导入单条或多条 `Gemini.app` 原生 `refresh_token` / JSON 备份文件文本。
pub async fn import_gemini_tokens_payload(raw: &str) -> anyhow::Result<Vec<GeminiAccount>> {
    struct ImportCandidate {
        refresh_token: String,
        email: Option<String>,
        project_id: Option<String>,
    }

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("导入内容不能为空。");
    }

    let mut candidates: Vec<ImportCandidate> = Vec::new();
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        let arr_opt = val
            .as_array()
            .cloned()
            .or_else(|| val.get("accounts").and_then(Value::as_array).cloned());
        if let Some(arr) = arr_opt {
            for item in arr {
                let rt = item
                    .get("refreshToken")
                    .or_else(|| item.get("refresh_token"))
                    .or_else(|| item.pointer("/token/refreshToken"))
                    .or_else(|| item.pointer("/token/refresh_token"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if rt.is_empty() {
                    continue;
                }
                let email = item
                    .get("email")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let pid = item
                    .get("projectId")
                    .or_else(|| item.get("project_id"))
                    .or_else(|| item.pointer("/token/projectId"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                candidates.push(ImportCandidate {
                    refresh_token: rt.to_string(),
                    email,
                    project_id: pid,
                });
            }
        } else if let Some(rt) = val
            .get("refreshToken")
            .or_else(|| val.get("refresh_token"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            let email = val
                .get("email")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            candidates.push(ImportCandidate {
                refresh_token: rt.trim().to_string(),
                email,
                project_id: None,
            });
        }
    } else {
        for line in trimmed.lines() {
            let tok = line.trim();
            if !tok.is_empty() && !tok.starts_with('#') {
                candidates.push(ImportCandidate {
                    refresh_token: tok.to_string(),
                    email: None,
                    project_id: None,
                });
            }
        }
    }

    if candidates.is_empty() {
        bail!("未在输入中解析到有效的 refresh_token。");
    }

    let mut imported = Vec::new();
    let mut last_err = None;
    for item in candidates {
        match import_single_refresh_token(
            &item.refresh_token,
            item.email.as_deref(),
            item.project_id.as_deref(),
        )
        .await
        {
            Ok(acc) => imported.push(acc),
            Err(e) => last_err = Some(e),
        }
    }
    if imported.is_empty() {
        return Err(last_err.unwrap_or_else(|| anyhow::anyhow!("全部 Token 导入失败")));
    }
    Ok(imported)
}

/// 导出选中（或全部）Gemini 账号为格式化 JSON 字符串。
pub fn export_gemini_accounts_json(account_ids: Option<&[String]>) -> anyhow::Result<(String, usize)> {
    let state = load_gemini_state();
    let selected: Vec<&GeminiAccount> = match account_ids {
        Some(ids) if !ids.is_empty() => state
            .accounts
            .iter()
            .filter(|a| ids.iter().any(|id| id == &a.id))
            .collect(),
        _ => state.accounts.iter().collect(),
    };
    if selected.is_empty() {
        bail!("没有可导出的 Gemini 账号。");
    }
    let items: Vec<ExportedGeminiAccountItem> = selected
        .iter()
        .map(|a| ExportedGeminiAccountItem {
            email: a.email.clone(),
            name: a.name.clone(),
            label: a.label.clone(),
            refresh_token: a.token.refresh_token.clone(),
            project_id: a.token.project_id.clone(),
            oauth_client_key: a.token.oauth_client_key.clone(),
            proxy_mode: a.proxy_mode.clone(),
            egress_proxy_url: a.egress_proxy_url.clone(),
        })
        .collect();
    let count = items.len();
    let json = serde_json::to_string_pretty(&items)?;
    Ok((json, count))
}

/// 将选中（或全部）Gemini 账号以 `0600` 权限原子导出至指定 JSON 文件。
pub fn export_gemini_accounts_to_file(
    account_ids: Option<&[String]>,
    target_path: &Path,
) -> anyhow::Result<usize> {
    let (json, count) = export_gemini_accounts_json(account_ids)?;
    swivox_core::settings::atomic_write_private(target_path, json.as_bytes())
        .with_context(|| format!("导出 Gemini 账号至 {} 失败", target_path.display()))?;
    Ok(count)
}

/// 确保指定 Gemini 账号使用原生客户端凭据且 Access Token 处于有效期内；若临期或 `force == true`，刷新并落盘。
pub async fn ensure_fresh_gemini_account_token(
    account_id: &str,
    force: bool,
    proxy_override: Option<&str>,
) -> anyhow::Result<GeminiAccount> {
    let state_snapshot = load_gemini_state();
    let acc = state_snapshot
        .accounts
        .iter()
        .find(|a| a.id == account_id)
        .cloned()
        .with_context(|| format!("未找到 Gemini 账号: {account_id}"))?;

    if !acc.is_native_gemini_oauth() {
        bail!(
            "账号「{}」使用的是旧版非原生凭据，缺少 Gemini.app 独立额度与切号权限；请点击该账号右侧的「重新授权」完成 Gemini 原生登录。",
            acc.email
        );
    }

    let now = Utc::now().timestamp();
    let still_fresh = !force
        && !acc.token.access_token.trim().is_empty()
        && acc.token.expiry_timestamp > now + TOKEN_REFRESH_SKEW_SECONDS;
    if still_fresh {
        return Ok(acc);
    }

    let resolved_proxy = match proxy_override.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => Some(s.to_string()),
        None => effective_proxy_for_gemini_account(Some(&acc), &state_snapshot)?,
    };
    let refreshed =
        refresh_native_gemini_access_token(&acc.token.refresh_token, resolved_proxy.as_deref())
            .await?;

    let _guard = lock_state();
    let mut state = load_state_unlocked();
    let slot = state
        .accounts
        .iter_mut()
        .find(|a| a.id == account_id)
        .with_context(|| format!("未找到 Gemini 账号: {account_id}"))?;
    slot.token.access_token = refreshed.access_token;
    slot.token.refresh_token = refreshed.refresh_token;
    slot.token.expiry_timestamp = refreshed.expiry_timestamp;
    if refreshed.id_token.is_some() {
        slot.token.id_token = refreshed.id_token;
    }
    slot.token.oauth_client_key = GEMINI_MACOS_CLIENT_KEY.to_string();
    let updated = slot.clone();
    save_state_unlocked(&state)?;
    Ok(updated)
}

/// 刷新单个 Gemini 账号的独立 5h / 7d（`RobinService/GetUsageInfo`）实时额度并落盘。
pub async fn refresh_gemini_account_quota(
    account_id: &str,
) -> anyhow::Result<GeminiQuotaSnapshot> {
    let mut acc = ensure_fresh_gemini_account_token(account_id, false, None).await?;
    let state_snapshot = load_gemini_state();
    let proxy = effective_quota_proxy_for_gemini_account(Some(&acc), &state_snapshot)?;

    let mut snap_res = fetch_native_gemini_quota(&acc.token.access_token, proxy.as_deref()).await;
    if snap_res.is_err() {
        acc = ensure_fresh_gemini_account_token(account_id, true, proxy.as_deref()).await?;
        snap_res = fetch_native_gemini_quota(&acc.token.access_token, proxy.as_deref()).await;
    }
    let snap = snap_res?;

    let _guard = lock_state();
    let mut state = load_state_unlocked();
    if let Some(slot) = state.accounts.iter_mut().find(|a| a.id == account_id) {
        slot.quota = Some(snap.clone());
        save_state_unlocked(&state)?;
    }
    Ok(snap)
}

pub async fn refresh_all_gemini_quotas() -> Vec<(String, Result<GeminiQuotaSnapshot, String>)> {
    let ids: Vec<String> = load_gemini_state()
        .accounts
        .into_iter()
        .filter(|a| !a.disabled)
        .map(|a| a.id)
        .collect();
    let mut handles = Vec::with_capacity(ids.len());
    for id in ids {
        handles.push(tokio::spawn(async move {
            let res = refresh_gemini_account_quota(&id)
                .await
                .map_err(|e| e.to_string());
            (id, res)
        }));
    }
    let mut results = Vec::with_capacity(handles.len());
    for h in handles {
        if let Ok(pair) = h.await {
            results.push(pair);
        }
    }
    results
}

pub fn update_cached_quota_from_lamplighter(account_id: &str, snap: GeminiQuotaSnapshot) {
    let _guard = lock_state();
    let mut state = load_state_unlocked();
    if let Some(slot) = state.accounts.iter_mut().find(|a| a.id == account_id) {
        slot.quota = Some(snap);
        let _ = save_state_unlocked(&state);
    }
}

pub fn update_gemini_account(input: GeminiAccountEditInput) -> anyhow::Result<GeminiAccount> {
    let trimmed_mode = input.proxy_mode.trim();
    let mode = match trimmed_mode.to_ascii_lowercase().as_str() {
        "custom" => "custom".to_string(),
        "direct" => "direct".to_string(),
        _ if trimmed_mode.starts_with("node:") => trimmed_mode.to_string(),
        _ => "inherit".to_string(),
    };
    let clean_proxy = match input.egress_proxy_url.as_deref().map(str::trim) {
        Some(url) if !url.is_empty() => Some(validate_proxy_url(url)?),
        _ => None,
    };
    if mode == "custom" && clean_proxy.is_none() {
        bail!("已选择自定义账号代理，请填写合法的代理地址（如 http://127.0.0.1:7890）。");
    }

    let _guard = lock_state();
    let mut state = load_state_unlocked();
    let slot = state
        .accounts
        .iter_mut()
        .find(|a| a.id == input.account_id)
        .with_context(|| format!("未找到 Gemini 账号: {}", input.account_id))?;
    slot.label = input
        .label
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    slot.proxy_mode = mode;
    slot.egress_proxy_url = clean_proxy;
    slot.disabled = input.disabled;
    if !input.disabled {
        slot.disabled_reason = None;
    }
    let out = slot.clone();
    save_state_unlocked(&state)?;
    Ok(out)
}

pub fn delete_gemini_account(account_id: &str) -> anyhow::Result<()> {
    let _guard = lock_state();
    let mut state = load_state_unlocked();
    let before = state.accounts.len();
    state.accounts.retain(|a| a.id != account_id);
    if state.accounts.len() == before {
        bail!("未找到要删除的 Gemini 账号: {account_id}");
    }
    if state.active_account_id.as_deref() == Some(account_id) {
        state.active_account_id = state.accounts.first().map(|a| a.id.clone());
    }
    if state.mounted_app_account_id.as_deref() == Some(account_id) {
        state.mounted_app_account_id = None;
    }
    remove_account_session_vault(account_id);
    save_state_unlocked(&state)
}

/// 将本机当前已登录的 `Gemini.app` 原生会话非破坏性同步归档至所属账号保险库。
pub fn capture_live_gemini_app_session_now(include_http_storages: bool) {
    let _guard = lock_state();
    let mut state = load_state_unlocked();
    if sync_live_session_to_vault_non_destructive(&mut state, include_http_storages) {
        let _ = save_state_unlocked(&state);
    }
}

pub fn update_gemini_launch_settings(
    custom_app_path: String,
    launch_proxy_mode: String,
    launch_proxy_url: String,
) -> anyhow::Result<GeminiPluginState> {
    let trimmed_mode = launch_proxy_mode.trim();
    let mode = match trimmed_mode.to_ascii_lowercase().as_str() {
        "custom" => "custom".to_string(),
        "direct" => "direct".to_string(),
        _ if trimmed_mode.starts_with("node:") => trimmed_mode.to_string(),
        _ => "inherit".to_string(),
    };
    let clean_url = if launch_proxy_url.trim().is_empty() {
        String::new()
    } else {
        validate_proxy_url(&launch_proxy_url)?
    };
    if mode == "custom" && clean_url.is_empty() {
        bail!("自定义启动代理模式下请填写合法的代理地址。");
    }

    let state = {
        let _guard = lock_state();
        let mut state = load_state_unlocked();
        state.custom_app_path = custom_app_path.trim().to_string();
        state.launch_proxy_mode = mode;
        state.launch_proxy_url = clean_url;
        save_state_unlocked(&state)?;
        state
    };

    // 若 Swivox 当前已托管运行 ProxyBridge，在释放 GEMINI_STATE_LOCK 后即时同步（直连则停止，换节点则重载）
    let pb = inspect_proxy_bridge_status();
    if pb.managed_running {
        let active_acc = state
            .active_account_id
            .as_deref()
            .and_then(|id| state.accounts.iter().find(|a| a.id == id));
        if let Ok(eff_proxy) = effective_proxy_for_gemini_account(active_acc, &state) {
            let install = discover_gemini_installation(Some(&state.custom_app_path));
            let target_path = if cfg!(target_os = "macos") {
                install.bundle_path
            } else {
                install.executable_path
            };
            let _ = ensure_proxy_bridge_for_gemini(
                &state.proxy_bridge_mode,
                eff_proxy.as_deref(),
                target_path.as_deref(),
                state.proxy_bridge_dns_enabled,
                false,
            );
        }
    }
    Ok(state)
}

pub fn set_gemini_proxy_bridge_mode(mode: &str) -> anyhow::Result<GeminiPluginState> {
    let clean = match mode.trim().to_ascii_lowercase().as_str() {
        "enabled" => "enabled".to_string(),
        "disabled" => "disabled".to_string(),
        _ => "auto".to_string(),
    };
    let state = {
        let _guard = lock_state();
        let mut state = load_state_unlocked();
        state.proxy_bridge_mode = clean.clone();
        save_state_unlocked(&state)?;
        state
    };
    if clean == "disabled" {
        let _ = stop_managed_proxy_bridge();
    }
    Ok(state)
}

pub fn set_gemini_proxy_bridge_dns_enabled(enabled: bool) -> anyhow::Result<GeminiPluginState> {
    let _guard = lock_state();
    let mut state = load_state_unlocked();
    state.proxy_bridge_dns_enabled = enabled;
    save_state_unlocked(&state)?;
    Ok(state)
}

pub fn set_gemini_disable_autostart(enabled: bool) -> anyhow::Result<GeminiPluginState> {
    let _guard = lock_state();
    let mut state = load_state_unlocked();
    state.disable_gemini_autostart = enabled;
    save_state_unlocked(&state)?;
    Ok(state)
}

/// 将指定账号凭据同步写入 `~/.gemini/`（供离线 CLI / Code Mode 辅助进程读取）。
pub fn sync_account_to_dot_gemini_files(account: &GeminiAccount) -> anyhow::Result<PathBuf> {
    let dir = effective_dot_gemini_dir();
    let expiry = if account.token.expiry_timestamp > 0 {
        account.token.expiry_timestamp
    } else {
        Utc::now().timestamp() + 3600
    };
    let input = DotGeminiCredentialWriteInput {
        email: &account.email,
        access_token: &account.token.access_token,
        refresh_token: &account.token.refresh_token,
        expiry_unix_secs: expiry,
        id_token: account.token.id_token.as_deref(),
        project_id: account.token.project_id.as_deref(),
    };
    write_dot_gemini_credential_files_in(&dir, &input)?;
    Ok(dir)
}

/// 判断已运行的 `Gemini.app` 在普通「启动」操作下是否需要平滑重启以重新挂载会话或接管新拉起的 ProxyBridge 隧道。
pub fn should_restart_running_app_on_launch(
    active_account_id: Option<&str>,
    mounted_app_account_id: Option<&str>,
    active_vault_bound: bool,
    live_authenticated: bool,
    proxy_bridge_newly_started: bool,
) -> bool {
    if let Some(acc_id) = active_account_id {
        if mounted_app_account_id != Some(acc_id) {
            return true;
        }
        if active_vault_bound && !live_authenticated {
            return true;
        }
    }
    !live_authenticated && proxy_bridge_newly_started
}

/// 同步运行中的 ProxyBridge 与当前最新代理池分配（切换 `gemini_app` 槽位时由宿主调用）：
/// 若 `clear_plugin_override` 为真，先清除旧版插件级自定义代理覆盖，保证代理池槽位选择即时生效。
pub fn sync_running_proxy_bridge_for_current_state(
    clear_plugin_override: bool,
) -> anyhow::Result<Option<ProxyBridgeStartOutcome>> {
    let state = {
        let _guard = lock_state();
        let mut st = load_state_unlocked();
        if clear_plugin_override && st.launch_proxy_mode != "inherit" {
            st.launch_proxy_mode = "inherit".to_string();
            save_state_unlocked(&st)?;
        }
        st
    };

    let pb = inspect_proxy_bridge_status();
    if !pb.managed_running {
        return Ok(None);
    }

    let active_acc = state
        .active_account_id
        .as_deref()
        .and_then(|id| state.accounts.iter().find(|a| a.id == id));
    let eff_proxy = effective_proxy_for_gemini_account(active_acc, &state)?;
    let install = discover_gemini_installation(Some(&state.custom_app_path));
    let target_path = if cfg!(target_os = "macos") {
        install.bundle_path
    } else {
        install.executable_path
    };
    let outcome = ensure_proxy_bridge_for_gemini(
        &state.proxy_bridge_mode,
        eff_proxy.as_deref(),
        target_path.as_deref(),
        state.proxy_bridge_dns_enabled,
        false,
    )?;
    Ok(Some(outcome))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSessionSyncReport {
    pub live_authenticated: bool,
    pub active_account_email: Option<String>,
    pub active_account_bound: bool,
    pub live_owner_email: Option<String>,
    pub live_owner_matches_active: bool,
}

/// 立即扫描、按 GAIA ID 核验并同步本机 `Gemini.app` 当前已登录的原生会话至真实所属账号保险库，
/// 返回详细的同步与归属比对报告（可准确识别“客户端登录了另一个账号”的场景）。
pub fn sync_or_capture_live_gemini_session_detailed() -> LiveSessionSyncReport {
    let _guard = lock_state();
    let mut state = load_state_unlocked();
    let live_auth = live_app_has_authenticated_session();
    if sync_live_session_to_vault_non_destructive(&mut state, true) {
        let _ = save_state_unlocked(&state);
    }
    let active_acc = state
        .active_account_id
        .as_deref()
        .and_then(|id| state.accounts.iter().find(|a| a.id == id))
        .or_else(|| state.accounts.first());
    let active_account_email = active_acc.map(|a| a.email.clone());
    let active_account_bound =
        active_acc.is_some_and(|acc| account_has_bound_app_session(&acc.id, Some(&state)));
    let live_owner_id = live_auth.then(|| live_session_owner_account_id(&state)).flatten();
    let live_owner_email = live_owner_id.as_deref().and_then(|oid| {
        state
            .accounts
            .iter()
            .find(|a| a.id == oid)
            .map(|a| a.email.clone())
    });
    let live_owner_matches_active = match (active_acc, live_owner_id.as_deref()) {
        (Some(acc), Some(oid)) => acc.id == oid,
        _ => false,
    };
    LiveSessionSyncReport {
        live_authenticated: live_auth,
        active_account_email,
        active_account_bound,
        live_owner_email,
        live_owner_matches_active,
    }
}

/// 立即扫描并同步本机 `Gemini.app` 当前已登录的原生会话至所属账号保险库，返回 `(客户端是否已登录, 已绑定账号邮箱)`。
pub fn sync_or_capture_live_gemini_session() -> (bool, Option<String>) {
    let report = sync_or_capture_live_gemini_session_detailed();
    let bound_email = report
        .active_account_bound
        .then_some(report.active_account_email)
        .flatten();
    (report.live_authenticated, bound_email)
}

/// 清空当前激活账号的客户端加密会话绑定（同时停止 `Gemini.app`、先无损归档其他账号实时会话并清理实时残留），以便用户重新登录绑定正确账号。
pub async fn reset_active_account_session_vault() -> anyhow::Result<String> {
    let state_snap = load_gemini_state();
    let active = state_snap
        .active_account_id
        .as_deref()
        .and_then(|id| state_snap.accounts.iter().find(|a| a.id == id))
        .or_else(|| state_snap.accounts.first())
        .cloned()
        .context("当前没有可重置会话绑定的 Gemini 账号。")?;

    let custom_path = state_snap.custom_app_path.clone();
    let install = discover_gemini_installation(Some(&custom_path));
    if install.found {
        let stop_path = custom_path.clone();
        let _ = tokio::task::spawn_blocking(move || stop_gemini_app(Some(&stop_path)))
            .await
            .context("停止运行中的 Gemini.app 失败")??;
    }

    let _guard = lock_state();
    let mut state = load_state_unlocked();
    // 若磁盘上实际登录的是另一账号，先无损归档至其真实保险库，再仅清除当前激活账号的绑定与 live 残留
    let _ = sync_live_session_to_vault_non_destructive(&mut state, true);
    remove_account_session_vault(&active.id);
    clear_live_gemini_app_session_files();
    state.mounted_app_account_id = Some(active.id.clone());
    save_state_unlocked(&state)?;
    Ok(active.email)
}

/// 按当前激活的 Gemini 账号挂载其专属原生加密会话快照（`app-sessions/<account_id>/`）与免 TUN 代理，启动或重启 `/Applications/Gemini.app`。
pub async fn launch_active_gemini_client(
    restart_if_running: bool,
) -> anyhow::Result<GeminiLaunchOutcome> {
    capture_live_gemini_app_session_now(false);
    let state = load_gemini_state();
    let candidate = state
        .active_account_id
        .as_deref()
        .and_then(|id| state.accounts.iter().find(|a| a.id == id))
        .cloned()
        .or_else(|| {
            state
                .accounts
                .iter()
                .find(|a| !a.disabled && a.is_native_gemini_oauth())
                .cloned()
        });

    let active_acc = match candidate {
        Some(acc) if acc.is_native_gemini_oauth() => {
            let need_id_token = !is_test_thread_override_active()
                && extract_jwt_sub(acc.token.id_token.as_deref()).is_none();
            let fresh = ensure_fresh_gemini_account_token(&acc.id, need_id_token, None)
                .await
                .unwrap_or(acc);
            let _ = sync_account_to_dot_gemini_files(&fresh);
            Some(fresh)
        }
        other => other,
    };

    let state_before_launch = load_gemini_state();
    let custom_path_probe = state_before_launch.custom_app_path.clone();
    let install = discover_gemini_installation(Some(&custom_path_probe));
    let proxy = effective_proxy_for_gemini_account(active_acc.as_ref(), &state_before_launch)?;
    let bridge_mode = state_before_launch.proxy_bridge_mode.clone();
    let bridge_dns_enabled = state_before_launch.proxy_bridge_dns_enabled;

    // 先确保 ProxyBridge 透明代理就绪，再决定是否重启/启动 Gemini.app，杜绝客户端启动早于隧道生效的竞态
    let target_for_bridge = if cfg!(target_os = "macos") {
        install.bundle_path.clone()
    } else {
        install.executable_path.clone()
    };
    let proxy_for_bridge = proxy.clone();
    let bridge_mode_for_task = bridge_mode.clone();
    let bridge_res = tokio::task::spawn_blocking(move || {
        ensure_proxy_bridge_for_gemini(
            &bridge_mode_for_task,
            proxy_for_bridge.as_deref(),
            target_for_bridge.as_deref(),
            bridge_dns_enabled,
            false,
        )
    })
    .await
    .context("执行 ProxyBridge 透明代理准备任务失败")?;

    let (proxy_bridge_active, proxy_bridge_newly_started, proxy_bridge_note) = match bridge_res {
        Ok(ProxyBridgeStartOutcome::Running {
            reused_existing,
            redacted_proxy,
            ..
        }) => (
            true,
            !reused_existing,
            Some(format!("ProxyBridge 免 TUN 透明代理已接管（{redacted_proxy}）")),
        ),
        Ok(ProxyBridgeStartOutcome::AwaitingSystemApproval {
            redacted_proxy, ..
        }) => (
            true,
            true,
            Some(format!(
                "ProxyBridge 尚未放行（{redacted_proxy}）：请先在「系统设置 → 通用 → 登录项与扩展 → 网络扩展 (i)」开启 ProxyBridge 开关后再点登录"
            )),
        ),
        Ok(_) => (false, false, None),
        Err(err) => {
            if bridge_mode.eq_ignore_ascii_case("enabled") {
                return Err(err);
            }
            (false, false, Some(format!("ProxyBridge 未接管（{err}）")))
        }
    };

    let live_authenticated = live_app_has_authenticated_session();
    let active_vault_bound = active_acc
        .as_ref()
        .is_some_and(|acc| account_has_bound_app_session(&acc.id, None));
    let needs_session_remount = should_restart_running_app_on_launch(
        active_acc.as_ref().map(|a| a.id.as_str()),
        state_before_launch.mounted_app_account_id.as_deref(),
        active_vault_bound,
        live_authenticated,
        proxy_bridge_newly_started,
    );
    let should_stop_first = install.running && (restart_if_running || needs_session_remount);
    if should_stop_first {
        let stop_path = custom_path_probe.clone();
        let _ = tokio::task::spawn_blocking(move || stop_gemini_app(Some(&stop_path)))
            .await
            .context("停止运行中的 Gemini.app 失败")??;
    }

    let app_is_stopped = !install.running || should_stop_first;
    // 在进入 state_lock() 临界区前先行预热 macOS 钥匙串主密钥缓存：
    // 若首次弹窗等待用户点击「始终允许」，绝不持有 GEMINI_STATE_LOCK 阻塞后台状态与额度轮询 RPC。
    if app_is_stopped
        && active_acc.is_some()
        && !active_vault_bound
        && !is_test_thread_override_active()
    {
        let _ = tokio::task::spawn_blocking(|| {
            let _ = crate::argo_crypt::load_argo_credentials_key(true);
        })
        .await;
    }
    let active_acc_id_for_prep = active_acc.as_ref().map(|a| a.id.clone());
    let prep_task = move || {
        let _guard = lock_state();
        let mut state_mut = load_state_unlocked();
        let mut injected = false;
        let mut prep_out = SessionPrepareOutcome::NeedsInitialAppSignIn;
        if let Some(ref acc_id) = active_acc_id_for_prep {
            if state_mut.active_account_id.is_none() {
                state_mut.active_account_id = Some(acc_id.clone());
            }
            if app_is_stopped {
                let (prep, _) =
                    prepare_live_session_for_stopped_app_with_note(&mut state_mut, acc_id, true)?;
                injected = prep.is_authenticated();
                prep_out = prep;
                save_state_unlocked(&state_mut)?;
            } else {
                let changed = sync_live_session_to_vault_non_destructive(&mut state_mut, false);
                if changed {
                    save_state_unlocked(&state_mut)?;
                }
                injected = account_has_bound_app_session(acc_id, Some(&state_mut))
                    && live_app_has_authenticated_session();
                if injected {
                    prep_out = SessionPrepareOutcome::RestoredBoundSession;
                }
            }
        }
        Ok::<(String, bool, SessionPrepareOutcome), anyhow::Error>((
            state_mut.custom_app_path.clone(),
            injected,
            prep_out,
        ))
    };
    let (custom_path, account_injected, _prep_outcome) = if is_test_thread_override_active() {
        prep_task()?
    } else {
        tokio::task::spawn_blocking(prep_task)
            .await
            .context("准备 Gemini.app 会话凭据任务失败")??
    };

    // 在账号 Data/<userAlias> 会话恢复落盘后、拉起 Gemini.app 前自动补齐/迁移所有已启用 MCP 工具缓存与实验开关（零 SQLite 锁竞争）
    if app_is_stopped && !is_test_thread_override_active() {
        let _ = crate::mcp::ensure_enabled_gemini_mcp_tools_hydrated(Some(&custom_path)).await;
    }

    // 若用户开启了「禁止 Gemini 自启动」增强守护，启动前自动锁止客户端自启偏好并注销反弹登录项。
    if state_before_launch.disable_gemini_autostart && !is_test_thread_override_active() {
        let guard_custom_path = custom_path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            crate::autostart::enforce_gemini_autostart_guard_if_enabled(
                true,
                Some(&guard_custom_path),
                false,
            );
        })
        .await;
    }

    let proxy_for_diag = proxy.clone();
    let proxy_env_diag = if is_test_thread_override_active() {
        None
    } else {
        tokio::task::spawn_blocking(move || {
            crate::proxy_bridge::diagnose_gemini_proxy_environment(proxy_for_diag.as_deref())
        })
        .await
        .ok()
        .flatten()
    };

    let mut outcome = tokio::task::spawn_blocking(move || {
        launch_gemini_app(Some(&custom_path), proxy.as_deref(), None, false)
    })
    .await
    .context("执行 Gemini.app 启动任务失败")??;

    outcome.restarted = outcome.restarted || should_stop_first;
    outcome.account_injected = account_injected;
    outcome.proxy_bridge_active = proxy_bridge_active;
    outcome.proxy_bridge_note = match (proxy_bridge_note, proxy_env_diag) {
        (Some(base), Some(diag)) => Some(format!("{base}；⚠ {}", diag.warning_zh)),
        (None, Some(diag)) => Some(format!("⚠ {}", diag.warning_zh)),
        (base, None) => base,
    };

    if !account_injected
        && let Some(ref acc) = active_acc
    {
        spawn_post_launch_session_watcher(acc.id.clone());
    }

    Ok(outcome)
}

/// 切换当前激活的 `Gemini.app` Google 账号：
/// 1. 校验该账号已通过 `Gemini.app` 原生 OAuth 客户端授权；
/// 2. 自动刷新（若即将过期）并同步写入 `~/.gemini/`；
/// 3. 若 `restart_app == true`（或 `Gemini.app` 当前未运行），先优雅停止 `Gemini.app` 归档旧号会话，
///    再挂载目标账号的 `app-sessions/<account_id>/` 原生加密会话快照并按免 TUN 隔离代理拉起 `Gemini.app`；
/// 4. 若目标账号尚未绑定首次客户端会话，启动后后台观察器将在用户首次点击「登录」完成回调瞬间自动捕获归档。
pub async fn switch_gemini_account(
    account_id: &str,
    restart_app: bool,
) -> anyhow::Result<GeminiSwitchOutcome> {
    let snapshot = load_gemini_state();
    let target = snapshot
        .accounts
        .iter()
        .find(|a| a.id == account_id)
        .cloned()
        .with_context(|| format!("未找到 Gemini 账号: {account_id}"))?;

    if !target.is_native_gemini_oauth() {
        bail!(
            "账号「{}」使用的是旧版非原生凭据，无法用于切换 Gemini.app 登录态；请先点击该账号右侧的「重新授权」完成 Gemini 原生登录。",
            target.email
        );
    }

    let need_id_token = !is_test_thread_override_active()
        && extract_jwt_sub(target.token.id_token.as_deref()).is_none();
    let acc = ensure_fresh_gemini_account_token(account_id, need_id_token, None)
        .await
        .unwrap_or(target);

    let synced_dir = sync_account_to_dot_gemini_files(&acc)?;
    let custom_probe = snapshot.custom_app_path.clone();
    let install = discover_gemini_installation(Some(&custom_probe));

    if restart_app && install.found {
        let stop_path = custom_probe.clone();
        let _ = tokio::task::spawn_blocking(move || stop_gemini_app(Some(&stop_path)))
            .await
            .context("停止运行中的 Gemini.app 失败")??;
    }

    let app_is_stopped = !install.running || (restart_app && install.found);
    let now = Utc::now().timestamp();
    let acc_id_for_prep = acc.id.clone();
    let allow_prompt = restart_app;
    // 仅当目标账号尚无合法已绑定保险库、且确实需要钥匙串直写时才预热主密钥，避免已绑定账号切换时误弹钥匙串授权框或阻塞切号。
    let target_vault_bound = account_has_bound_app_session(&acc.id, Some(&snapshot));
    if app_is_stopped
        && allow_prompt
        && !target_vault_bound
        && !is_test_thread_override_active()
    {
        let _ = tokio::task::spawn_blocking(|| {
            let _ = crate::argo_crypt::load_argo_credentials_key(true);
        })
        .await;
    }
    let switch_prep_task = move || {
        let _guard = lock_state();
        let mut state = load_state_unlocked();
        let (outcome, note) = if app_is_stopped {
            prepare_live_session_for_stopped_app_with_note(
                &mut state,
                &acc_id_for_prep,
                allow_prompt,
            )?
        } else {
            let _ = sync_live_session_to_vault_non_destructive(&mut state, false);
            let out = if account_has_bound_app_session(&acc_id_for_prep, Some(&state)) {
                SessionPrepareOutcome::RestoredBoundSession
            } else {
                SessionPrepareOutcome::NeedsInitialAppSignIn
            };
            (out, None)
        };
        state.active_account_id = Some(acc_id_for_prep.clone());
        if let Some(slot) = state.accounts.iter_mut().find(|a| a.id == acc_id_for_prep) {
            slot.last_used = now;
        }
        save_state_unlocked(&state)?;
        Ok::<(GeminiPluginState, SessionPrepareOutcome, Option<String>), anyhow::Error>((
            state, outcome, note,
        ))
    };
    let (state_after, prep_outcome, fallback_note) = if is_test_thread_override_active() {
        switch_prep_task()?
    } else {
        tokio::task::spawn_blocking(switch_prep_task)
            .await
            .context("切换 Gemini.app 会话凭据任务失败")??
    };
    let app_session_restored = prep_outcome.is_authenticated();

    let proxy = effective_proxy_for_gemini_account(Some(&acc), &state_after)?;
    let mut restarted_app = false;
    let mut bridge_suffix = String::new();
    if restart_app && install.found {
        let bridge_mode = state_after.proxy_bridge_mode.clone();
        let bridge_dns = state_after.proxy_bridge_dns_enabled;
        let target_for_bridge = if cfg!(target_os = "macos") {
            install.bundle_path.clone()
        } else {
            install.executable_path.clone()
        };
        let proxy_for_bridge = proxy.clone();
        let bridge_res = tokio::task::spawn_blocking(move || {
            ensure_proxy_bridge_for_gemini(
                &bridge_mode,
                proxy_for_bridge.as_deref(),
                target_for_bridge.as_deref(),
                bridge_dns,
                false,
            )
        })
        .await
        .context("切号时同步 ProxyBridge 透明代理失败")?;
        match bridge_res {
            Ok(ProxyBridgeStartOutcome::Running {
                redacted_proxy, ..
            }) => {
                bridge_suffix = format!("（ProxyBridge 免 TUN 已定向至 {redacted_proxy}）");
            }
            Ok(ProxyBridgeStartOutcome::AwaitingSystemApproval { .. }) => {
                bridge_suffix =
                    "（ProxyBridge 等待在「系统设置 → 隐私与安全性」点击一次允许扩展）".to_string();
            }
            Ok(_) => {}
            Err(err) => {
                if state_after.proxy_bridge_mode.eq_ignore_ascii_case("enabled") {
                    return Err(err);
                }
                bridge_suffix = format!("（ProxyBridge 未接管：{err}）");
            }
        }

        // 切号恢复目标账号会话后、拉起 Gemini.app 前同步水合已启用的 MCP 工具缓存与开关（与 launch_active_gemini_client 对齐）
        if !is_test_thread_override_active() {
            let _ = crate::mcp::ensure_enabled_gemini_mcp_tools_hydrated(Some(
                &state_after.custom_app_path,
            ))
            .await;
        }

        if state_after.disable_gemini_autostart && !is_test_thread_override_active() {
            let guard_custom_path = state_after.custom_app_path.clone();
            let _ = tokio::task::spawn_blocking(move || {
                crate::autostart::enforce_gemini_autostart_guard_if_enabled(
                    true,
                    Some(&guard_custom_path),
                    false,
                );
            })
            .await;
        }

        let proxy_for_diag = proxy.clone();
        if !is_test_thread_override_active()
            && let Ok(Some(diag)) = tokio::task::spawn_blocking(move || {
                crate::proxy_bridge::diagnose_gemini_proxy_environment(proxy_for_diag.as_deref())
            })
            .await
        {
            bridge_suffix.push_str(&format!("；⚠ {}", diag.warning_zh));
        }

        let custom_path = state_after.custom_app_path.clone();
        let proxy_clone = proxy.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            launch_gemini_app(Some(&custom_path), proxy_clone.as_deref(), None, true)
        })
        .await
        .context("重启 Gemini.app 任务失败")??;
        let _ = outcome;
        restarted_app = true;
        if !app_session_restored {
            spawn_post_launch_session_watcher(acc.id.clone());
        }
    }

    let main_window_sso_note = if restarted_app {
        match prep_outcome {
            SessionPrepareOutcome::DirectInjectedNativeSession => format!(
                "已通过本机钥匙串直写「{}」原生加密凭据、同步 ~/.gemini/ 并重启 Gemini.app，启动即已登录该账号{}。",
                acc.email, bridge_suffix
            ),
            SessionPrepareOutcome::RestoredBoundSession => format!(
                "已恢复「{}」的 Gemini.app 原生客户端登录态与 ~/.gemini/，并按隔离代理重启生效{}。",
                acc.email, bridge_suffix
            ),
            SessionPrepareOutcome::NeedsInitialAppSignIn => {
                if let Some(ref reason) = fallback_note {
                    format!(
                        "已清空旧号并重启 Gemini.app{}（{}，无法直写加密凭据）：下次切号在系统钥匙串弹窗点「始终允许」可实现免登录直切，或现在直接点「登录」并在浏览器选择「{}」完成绑定。",
                        bridge_suffix, reason, acc.email
                    )
                } else {
                    format!(
                        "已清空旧号并重启 Gemini.app{}：请在「登录 Gemini」窗口点击「登录」，并在浏览器中务必选择「{}」完成首次加密绑定（绑定后即可免登录热切）。",
                        bridge_suffix, acc.email
                    )
                }
            }
        }
    } else {
        format!(
            "已将「{}」设为当前激活账号并同步 ~/.gemini/（下次启动或重启 Gemini.app 时将自动挂载该账号会话）。",
            acc.email
        )
    };

    Ok(GeminiSwitchOutcome {
        account: acc,
        synced_dot_gemini_dir: synced_dir.display().to_string(),
        restarted_app,
        app_session_restored,
        proxy_applied: proxy
            .as_deref()
            .map(crate::proxy_bridge::redact_proxy_url_for_display),
        main_window_sso_note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reauth_with_new_refresh_token_invalidates_stale_session_vault() {
        let tmp = tempfile::tempdir().unwrap();
        let prev_acc =
            set_gemini_accounts_path_for_tests(Some(tmp.path().join("gemini/accounts.json")));
        let prev_sup = crate::session_vault::set_gemini_app_support_dir_for_tests(Some(
            tmp.path().join("app-support"),
        ));

        let mut state = GeminiPluginState::default();
        let old_tok = AntigravityTokenData {
            access_token: "ya29.old".to_string(),
            refresh_token: "1//0g_old_non_fst".to_string(),
            expiry_timestamp: 2_000_000_000,
            id_token: None,
            project_id: None,
            oauth_client_key: GEMINI_MACOS_CLIENT_KEY.to_string(),
            is_gcp_tos: false,
        };
        let saved1 = upsert_account_unlocked(
            &mut state,
            "reauth@example.com".to_string(),
            Some("User".to_string()),
            old_tok,
            None,
        );
        state.mounted_app_account_id = Some(saved1.id.clone());

        // 模拟旧非 FST 会话保险库
        let vault = crate::session_vault::account_vault_dir(&saved1.id);
        std::fs::create_dir_all(vault.join("data/user1")).unwrap();
        std::fs::write(vault.join("account_config"), b"123456789012345678").unwrap();
        std::fs::write(vault.join("data/user1/auth"), b"old-non-fst-auth").unwrap();
        assert!(crate::session_vault::account_has_bound_app_session(
            &saved1.id,
            Some(&state)
        ));

        // 同一 refresh_token 更新不应误删保险库
        let same_tok = AntigravityTokenData {
            access_token: "ya29.refreshed".to_string(),
            refresh_token: "1//0g_old_non_fst".to_string(),
            expiry_timestamp: 2_000_003_600,
            id_token: None,
            project_id: None,
            oauth_client_key: GEMINI_MACOS_CLIENT_KEY.to_string(),
            is_gcp_tos: false,
        };
        let _ = upsert_account_unlocked(
            &mut state,
            "reauth@example.com".to_string(),
            None,
            same_tok,
            None,
        );
        assert!(vault.join("data/user1/auth").is_file());
        assert_eq!(
            state.mounted_app_account_id.as_deref(),
            Some(saved1.id.as_str())
        );

        // 重新授权获得新的 FST refresh_token -> 必须立即失效旧保险库并清空 mounted 标记
        let new_fst_tok = AntigravityTokenData {
            access_token: "ya29.new_fst".to_string(),
            refresh_token: "1//0g_new_fst_token".to_string(),
            expiry_timestamp: 2_000_007_200,
            id_token: None,
            project_id: None,
            oauth_client_key: GEMINI_MACOS_CLIENT_KEY.to_string(),
            is_gcp_tos: false,
        };
        let saved2 = upsert_account_unlocked(
            &mut state,
            "reauth@example.com".to_string(),
            None,
            new_fst_tok,
            None,
        );
        assert_eq!(saved2.id, saved1.id);
        assert!(!vault.join("data/user1/auth").exists());
        assert!(state.mounted_app_account_id.is_none());

        crate::session_vault::set_gemini_app_support_dir_for_tests(prev_sup);
        set_gemini_accounts_path_for_tests(prev_acc);
    }
}
