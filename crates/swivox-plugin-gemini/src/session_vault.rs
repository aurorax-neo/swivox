//! `/Applications/Gemini.app`（`com.google.GeminiMacOS`）原生客户端会话保险库（Session Vault）。
//!
//! 背景与原理：
//! - 正式发行的 `PROD` 版 `Gemini.app`（`channel=PROD`）内部 `ArgoLib` 强制启用 Apple Team ID
//!   （`EQHXZ8M8AV.com.google.GeminiMacOS`）钥匙串 AEAD 加密：
//!   1. 命令行传入 `--refresh_token=` 会使 `JanusLibWrapperImpl` 置位 `disable_encryption = true`，
//!      触发 `argo_lib.cc:121` `"Encryption cannot be disabled in PROD builds"` -> `SIGABRT`；
//!   2. 主窗口仅从 `~/Library/Application Support/com.google.GeminiMacOS/config/`（`account_config` + `auth_<alias>`）
//!      及 `~/Library/HTTPStorages/com.google.GeminiMacOS/`（Web 登录 Cookie）加载登录态，不读取 `~/.gemini/`。
//! - 由于同一台 Mac 上 `EQHXZ8M8AV.com.google.GeminiMacOS` 钥匙串中的 2 把主密钥持久不变，
//!   本模块按 Swivox 账号 ID 在 `~/.swivox/plugins/data/gemini/app-sessions/<account_id>/` 下隔离快照
//!   每个账号由 `Gemini.app` 原生生成的 `config/` 与 `httpstorages/`：
//!   - 账号首次在 `Gemini.app` 内完成一次浏览器登录后自动捕获绑定（零钥匙串弹窗、零签名破坏）；
//!   - 后续启动、重启或多账号切换时，在 `Gemini.app` 停止状态下原子挂载目标账号的加密会话快照，
//!     使 `Gemini.app` 启动即处于目标账号已登录状态。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Context;
use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::accounts::{GeminiPluginState, effective_gemini_accounts_path};

thread_local! {
    static TEST_APP_SUPPORT_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    static TEST_HTTP_STORAGES_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
pub fn set_gemini_app_support_dir_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_APP_SUPPORT_DIR.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

#[doc(hidden)]
pub fn set_gemini_http_storages_dir_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_HTTP_STORAGES_DIR.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPrepareOutcome {
    /// 已从该账号的加密会话快照恢复至 `Gemini.app` 目录，启动后直接处于已登录状态。
    RestoredBoundSession,
    /// 该账号尚未绑定 `Gemini.app` 原生加密会话，已清空旧号残留以供首次登录自动捕获绑定。
    NeedsInitialAppSignIn,
}

fn is_argo_auth_filename(name: &str) -> bool {
    !name.ends_with(".swivox-tmp") && (name == "account_config" || name.starts_with("auth_"))
}

fn is_http_storage_session_filename(name: &str) -> bool {
    !name.ends_with(".swivox-tmp")
        && (name.starts_with("httpstorages.sqlite") || name.ends_with(".binarycookies"))
}

/// 提取 `config/` 目录下所有非空的 `auth_<user_alias>` 文件名集合。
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

/// 判断指定 `Argo` `config/` 目录是否包含有效的已登录账号文件（非空 `account_config` + 至少一个非空 `auth_<alias>`）。
pub fn has_authenticated_argo_config(config_dir: &Path) -> bool {
    let account_cfg = config_dir.join("account_config");
    let has_cfg = std::fs::metadata(&account_cfg)
        .map(|m| m.is_file() && m.len() > 0)
        .unwrap_or(false);
    has_cfg && !extract_argo_auth_aliases(config_dir).is_empty()
}

/// 判断本机当前 `Gemini.app` 目录中是否已存在已登录的原生会话。
pub fn live_app_has_authenticated_session() -> bool {
    let Some(app_sup) = effective_gemini_app_support_dir() else {
        return false;
    };
    has_authenticated_argo_config(&app_sup.join("config"))
}

/// 判断指定 Swivox Gemini 账号是否已在本地保险库（或当前挂载目录）中绑定了 `Gemini.app` 原生加密会话。
pub fn account_has_bound_app_session(account_id: &str, state: Option<&GeminiPluginState>) -> bool {
    let vault_cfg = account_vault_dir(account_id).join("config");
    if has_authenticated_argo_config(&vault_cfg) {
        return true;
    }
    if let Some(st) = state
        && st.mounted_app_account_id.as_deref() == Some(account_id)
        && live_app_has_authenticated_session()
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

    // 先清理目标目录中满足 predicate 但源目录已不存在的旧文件，避免残留跨账号 auth_<alias> 或旧 wal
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

fn snapshot_live_into_vault_dir(vault_dir: &Path, account_id: &str, include_http_storages: bool) -> anyhow::Result<()> {
    let Some(app_sup) = effective_gemini_app_support_dir() else {
        return Ok(());
    };
    let live_cfg = app_sup.join("config");
    if !has_authenticated_argo_config(&live_cfg) {
        return Ok(());
    }
    let vault_cfg = vault_dir.join("config");
    copy_filtered_files(&live_cfg, &vault_cfg, is_argo_auth_filename)?;

    if include_http_storages
        && let Some(live_http) = effective_gemini_http_storages_dir()
        && live_http.is_dir()
    {
        let vault_http = vault_dir.join("httpstorages");
        let _ = copy_filtered_files(&live_http, &vault_http, is_http_storage_session_filename)?;
    }

    let aliases: Vec<String> = extract_argo_auth_aliases(&vault_cfg).into_iter().collect();
    let meta = SessionVaultMeta {
        account_id: account_id.to_string(),
        captured_at: Utc::now().timestamp(),
        auth_aliases: aliases,
    };
    if let Ok(json_bytes) = serde_json::to_vec_pretty(&meta) {
        let _ = swivox_core::settings::atomic_write(&vault_dir.join("meta.json"), &json_bytes);
    }
    Ok(())
}

/// 根据现有保险库中的 `auth_<alias>` 指纹、`mounted_app_account_id` 与当前激活账号，
/// 推断本机 `Gemini.app` 当前已登录 `config/` 归属的 Swivox 账号 ID。
fn resolve_live_session_owner_id(state: &GeminiPluginState, live_cfg: &Path) -> Option<String> {
    let live_aliases = extract_argo_auth_aliases(live_cfg);
    if live_aliases.is_empty() {
        return None;
    }

    // 1. 优先精确匹配已有保险库中具有相同 auth_<alias> 的账号（避免误把 A 号会话覆盖给 B 号）
    let mut alias_matches: Vec<String> = state
        .accounts
        .iter()
        .filter(|acc| {
            let v_aliases = extract_argo_auth_aliases(&account_vault_dir(&acc.id).join("config"));
            !v_aliases.is_empty() && !v_aliases.is_disjoint(&live_aliases)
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

    // 2. 若 mounted_app_account_id 正在等待首次客户端登录（尚未拥有其他冲突的保险库），则归属给它
    if let Some(ref mounted) = state.mounted_app_account_id
        && state.accounts.iter().any(|a| &a.id == mounted)
    {
        let existing_vault_aliases =
            extract_argo_auth_aliases(&account_vault_dir(mounted).join("config"));
        if existing_vault_aliases.is_empty() || !existing_vault_aliases.is_disjoint(&live_aliases) {
            return Some(mounted.clone());
        }
    }

    // 3. 首次接管本机已有 Gemini.app 登录态：若从未挂载过且当前激活账号尚无保险库，则自动领养至当前激活账号
    if state.mounted_app_account_id.is_none()
        && let Some(ref active) = state.active_account_id
        && state.accounts.iter().any(|a| &a.id == active)
    {
        let existing_vault_aliases =
            extract_argo_auth_aliases(&account_vault_dir(active).join("config"));
        if existing_vault_aliases.is_empty() {
            return Some(active.clone());
        }
    }

    None
}

/// 非破坏性地将本机已登录的 `Gemini.app` 原生会话同步备份至对应账号的保险库。
/// 返回 `true` 表示 `state.mounted_app_account_id` 发生了更新（调用方应持久化 `state`）。
pub fn sync_live_session_to_vault_non_destructive(
    state: &mut GeminiPluginState,
    include_http_storages: bool,
) -> bool {
    let Some(app_sup) = effective_gemini_app_support_dir() else {
        return false;
    };
    let live_cfg = app_sup.join("config");
    if !has_authenticated_argo_config(&live_cfg) {
        return false;
    }

    if let Some(owner_id) = resolve_live_session_owner_id(state, &live_cfg) {
        let vault_dir = account_vault_dir(&owner_id);
        let _ = snapshot_live_into_vault_dir(&vault_dir, &owner_id, include_http_storages);
        if state.mounted_app_account_id.as_deref() != Some(owner_id.as_str()) {
            state.mounted_app_account_id = Some(owner_id);
            return true;
        }
    } else {
        // 兜底保护：绝不丢弃任何无法归属的已登录会话，备份到 _unassigned 供安全留存
        let unassigned_dir = effective_app_sessions_root().join("_unassigned");
        let _ = snapshot_live_into_vault_dir(&unassigned_dir, "_unassigned", include_http_storages);
    }
    false
}

/// 在 `Gemini.app` **已停止**的前提下，为目标账号挂载（或准备首次登录）原生客户端会话目录：
/// 1. 先将当前磁盘上已有的任何已登录会话无损归档至原所属账号保险库；
/// 2. 若目标账号已有绑定的加密会话快照，则原子恢复 `config/` 与 `HTTPStorages/`；
/// 3. 若目标账号尚未绑定客户端会话，则清空旧账号残留文件并记录 `mounted_app_account_id`，
///    以便 `Gemini.app` 启动后直接展示干净的首次登录页并在登录完成瞬间由后台观察器自动绑定。
pub fn prepare_live_session_for_stopped_app(
    state: &mut GeminiPluginState,
    target_account_id: &str,
) -> anyhow::Result<SessionPrepareOutcome> {
    let _ = sync_live_session_to_vault_non_destructive(state, true);

    let Some(app_sup) = effective_gemini_app_support_dir() else {
        state.mounted_app_account_id = Some(target_account_id.to_string());
        return Ok(SessionPrepareOutcome::NeedsInitialAppSignIn);
    };
    let live_cfg = app_sup.join("config");
    let live_http = effective_gemini_http_storages_dir();

    let target_vault = account_vault_dir(target_account_id);
    let target_vault_cfg = target_vault.join("config");

    if has_authenticated_argo_config(&target_vault_cfg) {
        copy_filtered_files(&target_vault_cfg, &live_cfg, is_argo_auth_filename)?;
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
        Ok(SessionPrepareOutcome::RestoredBoundSession)
    } else {
        clear_filtered_files(&live_cfg, is_argo_auth_filename);
        if let Some(ref http_dir) = live_http {
            clear_filtered_files(http_dir, is_http_storage_session_filename);
        }
        state.mounted_app_account_id = Some(target_account_id.to_string());
        Ok(SessionPrepareOutcome::NeedsInitialAppSignIn)
    }
}

/// 删除单个账号时同步清理其在 Swivox 本地保险库中的快照文件（不触碰本机当前运行中的 `Gemini.app` 目录）。
pub fn remove_account_session_vault(account_id: &str) {
    let vault_dir = account_vault_dir(account_id);
    if !vault_dir.is_dir() {
        return;
    }
    clear_filtered_files(&vault_dir.join("config"), |_| true);
    let _ = std::fs::remove_dir(vault_dir.join("config"));
    clear_filtered_files(&vault_dir.join("httpstorages"), |_| true);
    let _ = std::fs::remove_dir(vault_dir.join("httpstorages"));
    let _ = std::fs::remove_file(vault_dir.join("meta.json"));
    let _ = std::fs::remove_dir(&vault_dir);
}

/// 卸载插件并勾选“彻底清理本地数据”时清理所有保险库快照文件。
pub fn purge_all_session_vaults(root: &Path) {
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            clear_filtered_files(&path.join("config"), |_| true);
            let _ = std::fs::remove_dir(path.join("config"));
            clear_filtered_files(&path.join("httpstorages"), |_| true);
            let _ = std::fs::remove_dir(path.join("httpstorages"));
            let _ = std::fs::remove_file(path.join("meta.json"));
            let _ = std::fs::remove_dir(&path);
        }
    }
    let _ = std::fs::remove_dir(root);
}

/// 后台监听首次客户端登录：当用户在 `Gemini.app` 弹窗中点击一次「登录」并完成浏览器回调后，
/// `Argo` 会在 1 秒内写出加密的 `config/account_config` + `config/auth_<alias>`，
/// 本观察器立即自动捕获归档至 `target_account_id` 的保险库。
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
                // 额外等待 600ms 让 Argo 完成 Sign-in Cookie Exchange 落盘
                tokio::time::sleep(Duration::from_millis(600)).await;
                crate::accounts::capture_live_gemini_app_session_now(true);
                return;
            }
        }
    });
}
