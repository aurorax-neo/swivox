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
use std::time::Duration;

use anyhow::Context;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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
    #[serde(default)]
    pub auth_hashes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionPrepareOutcome {
    /// 已从该账号的加密会话快照恢复至 `Gemini.app` 目录，启动后直接处于已登录状态。
    RestoredBoundSession,
    /// 该账号尚未绑定 `Gemini.app` 原生加密会话，已清空旧号残留以供首次登录自动捕获绑定。
    NeedsInitialAppSignIn,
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

/// 判断指定 Swivox Gemini 账号是否已在本地保险库（或当前挂载目录）中绑定了 `Gemini.app` 原生加密会话。
pub fn account_has_bound_app_session(account_id: &str, state: Option<&GeminiPluginState>) -> bool {
    let vault_dir = account_vault_dir(account_id);
    if has_authenticated_session_in_root(&vault_dir, "data") {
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
    let meta = SessionVaultMeta {
        account_id: account_id.to_string(),
        captured_at: Utc::now().timestamp(),
        auth_aliases: aliases,
        auth_hashes: hashes,
    };
    if let Ok(json_bytes) = serde_json::to_vec_pretty(&meta) {
        let _ = swivox_core::settings::atomic_write(&vault_dir.join("meta.json"), &json_bytes);
    }
    Ok(())
}

/// 根据现有保险库中的认证密文 SHA-256 指纹、传统唯一别名、`mounted_app_account_id` 与当前激活账号，
/// 推断本机 `Gemini.app` 当前已登录会话归属的 Swivox 账号 ID。
fn resolve_live_session_owner_id(state: &GeminiPluginState, app_sup: &Path) -> Option<String> {
    let live_hashes = collect_auth_hashes_in_root(app_sup, "Data");
    let live_legacy_aliases = extract_argo_auth_aliases(&app_sup.join("config"));
    if live_hashes.is_empty() && live_legacy_aliases.is_empty() {
        return None;
    }

    // 1. 优先精确匹配已有保险库中具有相同认证密文 SHA-256 指纹的账号（即便多号同名为 Data/user1/auth 也能精准区分）
    if !live_hashes.is_empty() {
        let mut hash_matches: Vec<String> = state
            .accounts
            .iter()
            .filter(|acc| {
                let vh = collect_auth_hashes_in_root(&account_vault_dir(&acc.id), "data");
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

    // 3. 若 mounted_app_account_id 指向有效账号，归属给当前挂载账号（涵盖首次登录捕获与运行期 token 续期后密文变化）
    if let Some(ref mounted) = state.mounted_app_account_id
        && state.accounts.iter().any(|a| &a.id == mounted)
    {
        return Some(mounted.clone());
    }

    // 4. 首次接管本机已有 Gemini.app 登录态：若从未挂载过且当前激活账号尚无保险库，则自动领养至当前激活账号
    if state.mounted_app_account_id.is_none()
        && let Some(ref active) = state.active_account_id
        && state.accounts.iter().any(|a| &a.id == active)
        && !has_authenticated_session_in_root(&account_vault_dir(active), "data")
    {
        return Some(active.clone());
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
    if !has_authenticated_session_in_root(&app_sup, "Data") {
        return false;
    }

    if let Some(owner_id) = resolve_live_session_owner_id(state, &app_sup) {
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

/// 清空本机 `Gemini.app` 实时登录目录（根级 `account_config`、`Data/<user_alias>/` 认证用户目录、
/// 传统 `config/` 认证文件与 `HTTPStorages/` Cookie），不触碰全局应用设置，也不归档到保险库。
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
}

/// 在 `Gemini.app` **已停止**的前提下，为目标账号挂载（或准备首次登录）原生客户端会话目录：
/// 1. 先将当前磁盘上已有的任何已登录会话无损归档至原所属账号保险库；
/// 2. 若目标账号已有绑定的加密会话快照，则原子恢复 `account_config` + `Data/<alias>/*`（及兼容 `config/`）与 `HTTPStorages/`；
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
    let live_http = effective_gemini_http_storages_dir();
    let target_vault = account_vault_dir(target_account_id);

    if has_authenticated_session_in_root(&target_vault, "data") {
        // 先清空当前 live 会话残留，再原子恢复目标账号快照（防止两号不同别名或新旧布局混叠）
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
        Ok(SessionPrepareOutcome::RestoredBoundSession)
    } else {
        clear_live_gemini_app_session_files();
        state.mounted_app_account_id = Some(target_account_id.to_string());
        Ok(SessionPrepareOutcome::NeedsInitialAppSignIn)
    }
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
/// `Argo` 会在 1 秒内写出加密的 `account_config` + `Data/<user_alias>/auth`，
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
                // 额外等待 800ms 让 Argo 完成 Sign-in Cookie Exchange 与 per-user store 落盘
                tokio::time::sleep(Duration::from_millis(800)).await;
                crate::accounts::capture_live_gemini_app_session_now(true);
                return;
            }
        }
    });
}
