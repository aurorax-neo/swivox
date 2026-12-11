//! `/Applications/Gemini.app` 多 Google 账号 OAuth PKCE、5h/7d 配额刷新、账号弹窗编辑、多选导出与 `~/.gemini/` Code Mode 凭据同步。
//!
//! 隔离持久化于 `~/.swivox/plugins/gemini/accounts.json`（与 Antigravity 账号池物理隔离，支持一键互导）。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use swivox_core::antigravity::{
    AntigravityOAuthStartResponse, AntigravityQuotaSnapshot, AntigravityTokenData,
    DotGeminiCredentialWriteInput, TOKEN_REFRESH_SKEW_SECONDS, cancel_pending_oauth_session,
    complete_manual_oauth_callback, fetch_antigravity_quota,
    oauth::{ExchangedGoogleTokens, GoogleUserInfo},
    read_dot_gemini_credential_files_in, refresh_google_access_token, start_oauth_login_with_hint,
    wait_for_oauth_callback, write_dot_gemini_credential_files_in,
};
use uuid::Uuid;

use crate::process::{discover_gemini_installation, launch_gemini_app, resolve_gemini_launch_proxy, validate_proxy_url};

static GEMINI_STATE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn state_lock() -> &'static Mutex<()> {
    GEMINI_STATE_LOCK.get_or_init(|| Mutex::new(()))
}

thread_local! {
    static TEST_ACCOUNTS_PATH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    static TEST_DOT_GEMINI_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
pub fn set_gemini_accounts_path_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_ACCOUNTS_PATH.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

#[doc(hidden)]
pub fn set_dot_gemini_dir_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_DOT_GEMINI_DIR.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

pub fn effective_gemini_accounts_path() -> PathBuf {
    if let Some(p) = TEST_ACCOUNTS_PATH.with(|slot| slot.borrow().clone()) {
        return p;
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<AntigravityQuotaSnapshot>,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiPluginState {
    #[serde(default)]
    pub active_account_id: Option<String>,
    #[serde(default)]
    pub accounts: Vec<GeminiAccount>,
    #[serde(default)]
    pub custom_app_path: String,
    #[serde(default = "default_proxy_mode")]
    pub launch_proxy_mode: String,
    #[serde(default)]
    pub launch_proxy_url: String,
}

impl Default for GeminiPluginState {
    fn default() -> Self {
        Self {
            active_account_id: None,
            accounts: Vec::new(),
            custom_app_path: String::new(),
            launch_proxy_mode: default_proxy_mode(),
            launch_proxy_url: String::new(),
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
    "personal".to_string()
}

pub fn load_gemini_state() -> GeminiPluginState {
    let _guard = state_lock().lock().ok();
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
    let _guard = state_lock().lock().ok();
    save_state_unlocked(state)
}

fn save_state_unlocked(state: &GeminiPluginState) -> anyhow::Result<()> {
    let path = effective_gemini_accounts_path();
    let json = serde_json::to_string_pretty(state)?;
    swivox_core::settings::atomic_write(&path, json.as_bytes())
        .with_context(|| format!("保存 Gemini 账号状态失败: {}", path.display()))
}

pub fn effective_proxy_for_gemini_account(
    account: Option<&GeminiAccount>,
    state: &GeminiPluginState,
) -> anyhow::Result<Option<String>> {
    if let Some(acc) = account {
        match acc.proxy_mode.trim().to_ascii_lowercase().as_str() {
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
            _ => {}
        }
    }
    resolve_gemini_launch_proxy(&state.launch_proxy_mode, &state.launch_proxy_url, None)
}

fn upsert_account_unlocked(
    state: &mut GeminiPluginState,
    email: String,
    name: Option<String>,
    token: AntigravityTokenData,
    quota: Option<AntigravityQuotaSnapshot>,
) -> GeminiAccount {
    let now = Utc::now().timestamp();
    let clean_email = email.trim().to_string();
    if let Some(existing) = state
        .accounts
        .iter_mut()
        .find(|a| a.email.eq_ignore_ascii_case(&clean_email))
    {
        existing.email = clean_email;
        if let Some(n) = name.filter(|s| !s.trim().is_empty()) {
            existing.name = Some(n);
        }
        let prev_pid = existing.token.project_id.clone();
        existing.token = token;
        if existing.token.project_id.is_none() {
            existing.token.project_id = quota
                .as_ref()
                .and_then(|q| q.project_id.clone())
                .or(prev_pid);
        }
        if quota.is_some() {
            existing.quota = quota;
        }
        existing.disabled = false;
        existing.disabled_reason = None;
        existing.last_used = now;
        if state.active_account_id.is_none() {
            state.active_account_id = Some(existing.id.clone());
        }
        return existing.clone();
    }

    let id = Uuid::new_v4().to_string();
    let mut tok = token;
    if tok.project_id.is_none() {
        tok.project_id = quota.as_ref().and_then(|q| q.project_id.clone());
    }
    let acc = GeminiAccount {
        id: id.clone(),
        email: clean_email,
        name: name.filter(|s| !s.trim().is_empty()),
        label: None,
        token: tok,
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

/// 启动 Gemini Google OAuth PKCE (`S256`) 登录或指定账号重新授权（自动透传 `login_hint`）。
pub async fn start_gemini_oauth(
    client_key: Option<&str>,
    reauth_account_id: Option<&str>,
) -> anyhow::Result<AntigravityOAuthStartResponse> {
    let state = load_gemini_state();
    let target_acc = reauth_account_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|id| state.accounts.iter().find(|a| a.id == id));
    let login_hint = target_acc.map(|a| a.email.as_str());
    let effective_client_key = client_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| target_acc.map(|a| a.token.oauth_client_key.as_str()));
    start_oauth_login_with_hint(effective_client_key, login_hint).await
}

async fn finalize_oauth_exchange(
    tokens: ExchangedGoogleTokens,
    user: GoogleUserInfo,
) -> anyhow::Result<GeminiAccount> {
    let state_snapshot = load_gemini_state();
    let existing = state_snapshot
        .accounts
        .iter()
        .find(|a| a.email.eq_ignore_ascii_case(&user.email));
    let proxy = effective_proxy_for_gemini_account(existing, &state_snapshot).unwrap_or(None);
    let hint_pid = existing.and_then(|a| a.token.project_id.as_deref());
    let quota = fetch_antigravity_quota(&tokens.access_token, hint_pid, proxy.as_deref())
        .await
        .ok();
    let project_id = quota
        .as_ref()
        .and_then(|q| q.project_id.clone())
        .or_else(|| existing.and_then(|a| a.token.project_id.clone()));
    let token = AntigravityTokenData {
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        expiry_timestamp: tokens.expiry_timestamp,
        id_token: tokens.id_token,
        project_id,
        oauth_client_key: tokens.client_key,
        is_gcp_tos: false,
    };

    let _guard = state_lock().lock().ok();
    let mut state = load_state_unlocked();
    let saved = upsert_account_unlocked(
        &mut state,
        user.email.clone(),
        user.display_name(),
        token,
        quota,
    );
    save_state_unlocked(&state)?;
    Ok(saved)
}

pub async fn complete_gemini_oauth_wait(
    login_id: &str,
    target_account_id: Option<&str>,
) -> anyhow::Result<GeminiAccount> {
    let state = load_gemini_state();
    let target_acc = target_account_id
        .and_then(|id| state.accounts.iter().find(|a| a.id == id));
    let proxy = effective_proxy_for_gemini_account(target_acc, &state).unwrap_or(None);
    let (tokens, user) = wait_for_oauth_callback(login_id, proxy.as_deref()).await?;
    finalize_oauth_exchange(tokens, user).await
}

pub async fn complete_gemini_oauth_manual(
    callback_url_or_code: &str,
    target_account_id: Option<&str>,
) -> anyhow::Result<GeminiAccount> {
    let state = load_gemini_state();
    let target_acc = target_account_id
        .and_then(|id| state.accounts.iter().find(|a| a.id == id));
    let proxy = effective_proxy_for_gemini_account(target_acc, &state).unwrap_or(None);
    let (tokens, user) =
        complete_manual_oauth_callback(callback_url_or_code, proxy.as_deref()).await?;
    finalize_oauth_exchange(tokens, user).await
}

pub fn cancel_gemini_oauth() {
    cancel_pending_oauth_session();
}

/// 从本机 `~/.gemini/`（`jetski-standalone-oauth-token` / `oauth_creds.json`）导入当前登录账号。
pub async fn import_from_dot_gemini() -> anyhow::Result<GeminiAccount> {
    let dir = effective_dot_gemini_dir();
    let found = read_dot_gemini_credential_files_in(&dir)
        .with_context(|| format!("未在 {} 中检测到有效的 Google OAuth 凭据文件", dir.display()))?;
    import_single_refresh_token(
        &found.refresh_token,
        found.email.as_deref(),
        found.project_id.as_deref(),
        None,
    )
    .await
}

/// 一键将本机已登录的 Antigravity Google 账号同步导入到 Gemini 插件独立账号池（零重复浏览器登录）。
pub fn import_from_antigravity_accounts() -> anyhow::Result<usize> {
    let ag_state = swivox_core::antigravity::load_antigravity_state();
    if ag_state.accounts.is_empty() {
        bail!("当前 Antigravity 账号池为空，无可导入的 Google 账号。");
    }
    let _guard = state_lock().lock().ok();
    let mut state = load_state_unlocked();
    let mut imported = 0usize;
    for ag in ag_state.accounts {
        if ag.token.refresh_token.trim().is_empty() {
            continue;
        }
        let existed = state
            .accounts
            .iter()
            .any(|a| a.email.eq_ignore_ascii_case(&ag.email));
        let acc = upsert_account_unlocked(
            &mut state,
            ag.email,
            ag.name,
            ag.token,
            ag.quota,
        );
        if !existed {
            if let Some(slot) = state.accounts.iter_mut().find(|a| a.id == acc.id) {
                slot.label = ag.label;
                slot.proxy_mode = ag.proxy_mode;
                slot.egress_proxy_url = ag.egress_proxy_url;
            }
            imported += 1;
        }
    }
    save_state_unlocked(&state)?;
    Ok(imported)
}

async fn import_single_refresh_token(
    refresh_token: &str,
    hint_email: Option<&str>,
    hint_project_id: Option<&str>,
    client_key: Option<&str>,
) -> anyhow::Result<GeminiAccount> {
    let rt = refresh_token.trim();
    if rt.is_empty() {
        bail!("refresh_token 不能为空");
    }
    let state_snapshot = load_gemini_state();
    let proxy = effective_proxy_for_gemini_account(None, &state_snapshot).unwrap_or(None);
    let refreshed = refresh_google_access_token(rt, client_key, proxy.as_deref()).await?;

    let email = match hint_email.map(str::trim).filter(|s| !s.is_empty()) {
        Some(e) => e.to_string(),
        None => {
            swivox_core::antigravity::oauth::fetch_google_userinfo(
                &refreshed.access_token,
                proxy.as_deref(),
            )
            .await?
            .email
        }
    };
    let quota = fetch_antigravity_quota(&refreshed.access_token, hint_project_id, proxy.as_deref())
        .await
        .ok();
    let project_id = quota
        .as_ref()
        .and_then(|q| q.project_id.clone())
        .or_else(|| hint_project_id.map(ToString::to_string));

    let token = AntigravityTokenData {
        access_token: refreshed.access_token,
        refresh_token: refreshed.refresh_token,
        expiry_timestamp: refreshed.expiry_timestamp,
        id_token: refreshed.id_token,
        project_id,
        oauth_client_key: refreshed.client_key,
        is_gcp_tos: false,
    };

    let _guard = state_lock().lock().ok();
    let mut state = load_state_unlocked();
    let saved = upsert_account_unlocked(&mut state, email, None, token, quota);
    save_state_unlocked(&state)?;
    Ok(saved)
}

/// 导入单条或多条 `refresh_token` / JSON 备份文件文本。
pub async fn import_gemini_tokens_payload(raw: &str) -> anyhow::Result<Vec<GeminiAccount>> {
    struct ImportCandidate {
        refresh_token: String,
        email: Option<String>,
        project_id: Option<String>,
        client_key: Option<String>,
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
                let ckey = item
                    .get("oauthClientKey")
                    .or_else(|| item.get("oauth_client_key"))
                    .or_else(|| item.pointer("/token/oauthClientKey"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                candidates.push(ImportCandidate {
                    refresh_token: rt.to_string(),
                    email,
                    project_id: pid,
                    client_key: ckey,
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
                client_key: None,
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
                    client_key: None,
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
            item.client_key.as_deref(),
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
    swivox_core::settings::atomic_write(target_path, json.as_bytes())
        .with_context(|| format!("导出 Gemini 账号至 {} 失败", target_path.display()))?;
    Ok(count)
}

/// 确保指定 Gemini 账号的 Access Token 处于有效期内；若临期或 `force == true`，刷新并落盘。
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
    let refreshed = refresh_google_access_token(
        &acc.token.refresh_token,
        Some(&acc.token.oauth_client_key),
        resolved_proxy.as_deref(),
    )
    .await?;

    let _guard = state_lock().lock().ok();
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
    slot.token.oauth_client_key = refreshed.client_key;
    let updated = slot.clone();
    save_state_unlocked(&state)?;
    Ok(updated)
}

/// 刷新单个 Gemini 账号的 5h / 7d Cloud Code 实时配额并落盘。
pub async fn refresh_gemini_account_quota(
    account_id: &str,
) -> anyhow::Result<AntigravityQuotaSnapshot> {
    let mut acc = ensure_fresh_gemini_account_token(account_id, false, None).await?;
    let state_snapshot = load_gemini_state();
    let proxy = effective_proxy_for_gemini_account(Some(&acc), &state_snapshot)?;

    let mut snap_res = fetch_antigravity_quota(
        &acc.token.access_token,
        acc.token.project_id.as_deref(),
        proxy.as_deref(),
    )
    .await;
    if snap_res.is_err() {
        acc = ensure_fresh_gemini_account_token(account_id, true, proxy.as_deref()).await?;
        snap_res = fetch_antigravity_quota(
            &acc.token.access_token,
            acc.token.project_id.as_deref(),
            proxy.as_deref(),
        )
        .await;
    }
    let snap = snap_res?;

    let _guard = state_lock().lock().ok();
    let mut state = load_state_unlocked();
    if let Some(slot) = state.accounts.iter_mut().find(|a| a.id == account_id) {
        if let Some(ref pid) = snap.project_id {
            slot.token.project_id = Some(pid.clone());
        }
        slot.quota = Some(snap.clone());
        save_state_unlocked(&state)?;
    }
    Ok(snap)
}

pub async fn refresh_all_gemini_quotas() -> Vec<(String, Result<AntigravityQuotaSnapshot, String>)> {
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

pub fn update_cached_quota_from_lamplighter(account_id: &str, snap: AntigravityQuotaSnapshot) {
    let _guard = state_lock().lock().ok();
    let mut state = load_state_unlocked();
    if let Some(slot) = state.accounts.iter_mut().find(|a| a.id == account_id) {
        if let Some(ref pid) = snap.project_id {
            slot.token.project_id = Some(pid.clone());
        }
        slot.quota = Some(snap);
        let _ = save_state_unlocked(&state);
    }
}

pub fn update_gemini_account(input: GeminiAccountEditInput) -> anyhow::Result<GeminiAccount> {
    let mode = match input.proxy_mode.trim().to_ascii_lowercase().as_str() {
        "custom" => "custom".to_string(),
        "direct" => "direct".to_string(),
        _ => "inherit".to_string(),
    };
    let clean_proxy = match input.egress_proxy_url.as_deref().map(str::trim) {
        Some(url) if !url.is_empty() => Some(validate_proxy_url(url)?),
        _ => None,
    };
    if mode == "custom" && clean_proxy.is_none() {
        bail!("已选择自定义账号代理，请填写合法的代理地址（如 http://127.0.0.1:7890）。");
    }

    let _guard = state_lock().lock().ok();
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
    let _guard = state_lock().lock().ok();
    let mut state = load_state_unlocked();
    let before = state.accounts.len();
    state.accounts.retain(|a| a.id != account_id);
    if state.accounts.len() == before {
        bail!("未找到要删除的 Gemini 账号: {account_id}");
    }
    if state.active_account_id.as_deref() == Some(account_id) {
        state.active_account_id = state.accounts.first().map(|a| a.id.clone());
    }
    save_state_unlocked(&state)
}

pub fn update_gemini_launch_settings(
    custom_app_path: String,
    launch_proxy_mode: String,
    launch_proxy_url: String,
) -> anyhow::Result<GeminiPluginState> {
    let mode = match launch_proxy_mode.trim().to_ascii_lowercase().as_str() {
        "custom" => "custom".to_string(),
        "direct" => "direct".to_string(),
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

    let _guard = state_lock().lock().ok();
    let mut state = load_state_unlocked();
    state.custom_app_path = custom_app_path.trim().to_string();
    state.launch_proxy_mode = mode;
    state.launch_proxy_url = clean_url;
    save_state_unlocked(&state)?;
    Ok(state)
}

/// 将指定账号凭据同步写入 `~/.gemini/`（供 `Gemini.app` 内置 Code Mode `Helpers/agy` 立即识别，测试/离线场景跳过网络刷新直接同步）。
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

/// 切换当前激活的 Gemini 账号：
/// 1. 自动刷新（若即将过期）并将 OAuth 凭据写入 `~/.gemini/{oauth_creds.json, google_accounts.json, jetski-standalone-oauth-token}`；
/// 2. 更新 `active_account_id`；
/// 3. 若 `restart_app == true` 且本机已安装 `Gemini.app`，按该账号生效代理重启客户端。
pub async fn switch_gemini_account(
    account_id: &str,
    restart_app: bool,
) -> anyhow::Result<GeminiSwitchOutcome> {
    let acc = match ensure_fresh_gemini_account_token(account_id, false, None).await {
        Ok(fresh) => fresh,
        Err(_) => load_gemini_state()
            .accounts
            .into_iter()
            .find(|a| a.id == account_id)
            .with_context(|| format!("未找到 Gemini 账号: {account_id}"))?,
    };

    let synced_dir = sync_account_to_dot_gemini_files(&acc)?;
    let now = Utc::now().timestamp();
    let state_after = {
        let _guard = state_lock().lock().ok();
        let mut state = load_state_unlocked();
        state.active_account_id = Some(acc.id.clone());
        if let Some(slot) = state.accounts.iter_mut().find(|a| a.id == acc.id) {
            slot.last_used = now;
        }
        save_state_unlocked(&state)?;
        state
    };

    let proxy = effective_proxy_for_gemini_account(Some(&acc), &state_after)?;
    let mut restarted_app = false;
    if restart_app {
        let install = discover_gemini_installation(Some(&state_after.custom_app_path));
        if install.found {
            let outcome = launch_gemini_app(
                Some(&state_after.custom_app_path),
                proxy.as_deref(),
                true,
            )?;
            restarted_app = outcome.restarted || !install.running;
        }
    }

    Ok(GeminiSwitchOutcome {
        account: acc,
        synced_dot_gemini_dir: synced_dir.display().to_string(),
        restarted_app,
        proxy_applied: proxy,
        main_window_sso_note: "已同步更新 ~/.gemini/（Code Mode / Helpers/agy 凭据即时生效）；Gemini.app 主对话窗口的网页 SSO 会话受 Apple Team ID 钥匙串隔离保护，如需同步切换主窗口聊天账号请在应用右上角切换 Google 会话。".to_string(),
    })
}
