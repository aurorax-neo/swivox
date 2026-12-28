//! 服务商插件注册中心（纯外部独立插件包架构，本体零内置已安装插件）。
//!
//! 职责：
//! 1. 以磁盘 `~/.swivox/plugins/installed/<id>/plugin.json` 为唯一已安装事实来源；
//! 2. 在 `~/.swivox/plugins/registry.json` 中记录已安装插件的 `Enabled` / `Disabled` 状态与来源元数据；
//! 3. 合并远程仓库目录缓存（`catalog-cache.json` / 本地 `dist/plugins/index.json`）与存量老版本账号数据探测（`has_legacy_data`），
//!    在「插件中心」输出完整的 `PluginCatalogItem` 列表。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use swivox_plugin_api::{
    HostClientDetection, PLUGIN_API_VERSION, PluginCacheRootSpec, PluginHostCompatibility,
    PluginLamplighterAccount, PluginLifecycleState, PluginPackageManifest, PluginRuntimeSummary,
    PluginUiMode, current_platform_target, evaluate_host_compatibility, is_valid_plugin_id,
};

use crate::plugin_installer::{
    HOST_VERSION, compare_semver_newer, load_cached_remote_catalog, remove_managed_subdir_safely,
    resolve_compatible_remote_release_for_host, rollback_plugin_manifest,
};

pub const KNOWN_OFFICIAL_PLUGIN_IDS: [&str; 3] = ["codex", "antigravity", "gemini"];

static REGISTRY_STATE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn state_lock() -> &'static Mutex<()> {
    REGISTRY_STATE_LOCK.get_or_init(|| Mutex::new(()))
}

thread_local! {
    static TEST_REGISTRY_PATH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
pub fn set_plugin_registry_path_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_REGISTRY_PATH.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

fn effective_registry_path() -> PathBuf {
    if let Some(p) = TEST_REGISTRY_PATH.with(|slot| slot.borrow().clone()) {
        return p;
    }
    crate::paths::default_plugin_registry_path()
}

pub fn sanitize_plugin_id(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if cleaned.is_empty() {
        "unknown".to_string()
    } else {
        cleaned
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PluginRegistryRecord {
    pub state: PluginLifecycleState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default)]
    pub installed_at: Option<i64>,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginRegistryState {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub plugins: BTreeMap<String, PluginRegistryRecord>,
}

fn default_schema_version() -> u32 {
    1
}

impl Default for PluginRegistryState {
    fn default() -> Self {
        Self {
            schema_version: 1,
            plugins: BTreeMap::new(),
        }
    }
}

fn load_registry_unlocked() -> PluginRegistryState {
    let path = effective_registry_path();
    if !path.is_file() {
        return PluginRegistryState::default();
    }
    crate::settings::load_json_state_or_quarantine(&path)
}

fn save_registry_unlocked(state: &PluginRegistryState) -> anyhow::Result<()> {
    let path = effective_registry_path();
    let serialized = serde_json::to_string_pretty(state)?;
    crate::settings::atomic_write(&path, serialized.as_bytes())
        .with_context(|| format!("写入插件注册表失败: {}", path.display()))
}

pub fn load_plugin_registry() -> PluginRegistryState {
    let _guard = state_lock().lock().ok();
    load_registry_unlocked()
}

pub fn has_persisted_plugin_registry() -> bool {
    effective_registry_path().is_file()
}

/// 应用启动期确保 `registry.json` 已落盘（本体不预装任何插件）。
pub fn ensure_plugin_registry_persisted() -> anyhow::Result<PluginRegistryState> {
    let _guard = state_lock().lock().ok();
    let path = effective_registry_path();
    if path.is_file() {
        return Ok(load_registry_unlocked());
    }
    let initial = PluginRegistryState::default();
    save_registry_unlocked(&initial)?;
    Ok(initial)
}

pub(crate) fn record_plugin_installed(
    plugin_id: &str,
    version: &str,
    source_label: &str,
    initial_state: PluginLifecycleState,
) -> anyhow::Result<PluginRegistryState> {
    let _guard = state_lock().lock().ok();
    let mut reg = load_registry_unlocked();
    let now = Utc::now().timestamp();
    let prev_installed_at = reg.plugins.get(plugin_id).and_then(|r| r.installed_at);
    reg.plugins.insert(
        plugin_id.to_string(),
        PluginRegistryRecord {
            state: initial_state,
            version: Some(version.to_string()),
            source: Some(source_label.to_string()),
            installed_at: Some(prev_installed_at.unwrap_or(now)),
            updated_at: now,
        },
    );
    save_registry_unlocked(&reg)?;
    Ok(reg)
}

/// 读取指定插件已下载安装在 `~/.swivox/plugins/installed/<id>/plugin.json` 的有效清单。
pub fn installed_plugin_manifest(plugin_id: &str) -> Option<PluginPackageManifest> {
    let id = sanitize_plugin_id(plugin_id);
    if !is_valid_plugin_id(&id) {
        return None;
    }
    let manifest_path = crate::paths::default_plugin_installed_dir(&id).join("plugin.json");
    let raw = std::fs::read_to_string(manifest_path).ok()?;
    let manifest: PluginPackageManifest = serde_json::from_str(&raw).ok()?;
    manifest.validate().ok()?;
    if manifest.id != id {
        return None;
    }
    Some(manifest)
}

/// 枚举磁盘 `installed/` 下所有合法的已安装插件清单。
pub fn all_installed_plugin_manifests() -> Vec<PluginPackageManifest> {
    let dir = crate::paths::default_plugins_installed_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut list = Vec::new();
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str()
            && let Some(m) = installed_plugin_manifest(name)
        {
            list.push(m);
        }
    }
    list.sort_by(|a, b| {
        let rank = |id: &str| match id {
            "codex" => 0usize,
            "antigravity" => 1,
            "gemini" => 2,
            _ => 3,
        };
        rank(&a.id).cmp(&rank(&b.id)).then_with(|| a.id.cmp(&b.id))
    });
    list
}

/// 返回插件真实生效的生命周期状态：
/// 若 `installed/<id>/plugin.json` 不存在，即使旧 `registry.json` 残留 `Enabled`，也一律降级视为 `NotInstalled`。
pub fn plugin_state(plugin_id: &str) -> PluginLifecycleState {
    let id = sanitize_plugin_id(plugin_id);
    if installed_plugin_manifest(&id).is_none() {
        return PluginLifecycleState::NotInstalled;
    }
    let reg = load_plugin_registry();
    match reg.plugins.get(&id).map(|r| r.state) {
        Some(PluginLifecycleState::Disabled) => PluginLifecycleState::Disabled,
        _ => PluginLifecycleState::Enabled,
    }
}

pub fn is_plugin_installed(plugin_id: &str) -> bool {
    plugin_state(plugin_id).is_installed()
}

pub fn is_plugin_enabled(plugin_id: &str) -> bool {
    plugin_state(plugin_id).is_enabled()
}

pub fn enabled_plugin_manifests() -> Vec<PluginPackageManifest> {
    let reg = load_plugin_registry();
    all_installed_plugin_manifests()
        .into_iter()
        .filter(|m| {
            !matches!(
                reg.plugins.get(&m.id).map(|r| r.state),
                Some(PluginLifecycleState::Disabled)
            )
        })
        .collect()
}

pub fn enabled_plugin_ids() -> Vec<String> {
    enabled_plugin_manifests()
        .into_iter()
        .map(|m| m.id)
        .collect()
}

pub fn find_installed_manifest_by_lamplighter_id(
    client_or_plugin_id: &str,
) -> Option<PluginPackageManifest> {
    let needle = client_or_plugin_id.trim();
    if needle.is_empty() {
        return None;
    }
    if let Some(direct) = installed_plugin_manifest(needle) {
        return Some(direct);
    }
    all_installed_plugin_manifests().into_iter().find(|m| {
        m.id.eq_ignore_ascii_case(needle)
            || m.features
                .lamplighter
                .as_ref()
                .is_some_and(|l| l.client_id.trim().eq_ignore_ascii_case(needle))
    })
}

/// 检测本机是否存在该插件的存量账号或用户数据（供升级用户或卸载保留数据后提示「安装后自动恢复」）。
pub fn has_legacy_or_saved_plugin_data(plugin_id: &str) -> bool {
    let id = sanitize_plugin_id(plugin_id);
    let data_dir = crate::paths::default_plugin_data_dir(&id);
    if let Ok(mut rd) = std::fs::read_dir(&data_dir)
        && rd.next().is_some()
    {
        return true;
    }

    match id.as_str() {
        "codex" => {
            let oa = crate::paths::default_official_accounts_path();
            if let Ok(raw) = std::fs::read_to_string(oa)
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
                && val
                    .get("accounts")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|a| !a.is_empty())
            {
                return true;
            }
            let st = crate::paths::default_settings_path();
            if let Ok(raw) = std::fs::read_to_string(st)
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
                && val
                    .get("relay_profiles")
                    .or_else(|| val.get("relayProfiles"))
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|a| !a.is_empty())
            {
                return true;
            }
            false
        }
        "antigravity" => {
            let ag = crate::paths::default_antigravity_state_path();
            if let Ok(raw) = std::fs::read_to_string(ag)
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
                && val
                    .get("accounts")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|a| !a.is_empty())
            {
                return true;
            }
            false
        }
        "gemini" => {
            let legacy_gem = crate::paths::default_gemini_plugin_accounts_path();
            if let Ok(raw) = std::fs::read_to_string(legacy_gem)
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
                && val
                    .get("accounts")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|a| !a.is_empty())
            {
                return true;
            }
            false
        }
        _ => false,
    }
}

/// 切换已安装插件的开启 / 关闭状态（关闭时立即优雅停止其常驻子进程）。
pub async fn set_plugin_enabled(
    plugin_id: &str,
    enabled: bool,
) -> anyhow::Result<PluginRegistryState> {
    let id = sanitize_plugin_id(plugin_id);
    let manifest = installed_plugin_manifest(&id)
        .with_context(|| format!("插件 `{id}` 尚未下载安装，请先在插件中心安装"))?;

    let next_reg = {
        let _guard = state_lock().lock().ok();
        let mut reg = load_registry_unlocked();
        let rec = reg.plugins.entry(id.clone()).or_default();
        rec.state = if enabled {
            PluginLifecycleState::Enabled
        } else {
            PluginLifecycleState::Disabled
        };
        rec.version = Some(manifest.version);
        rec.updated_at = Utc::now().timestamp();
        if rec.installed_at.is_none() {
            rec.installed_at = Some(rec.updated_at);
        }
        save_registry_unlocked(&reg)?;
        reg
    };

    if enabled {
        crate::plugin_runner::sync_single_plugin_caches(&id).await;
    } else {
        crate::plugin_runner::stop_plugin_worker(&id).await;
        crate::plugin_runner::clear_plugin_sync_caches(&id);
    }

    Ok(next_reg)
}

/// 卸载指定插件：
/// 1. 若 `purge_user_data == true`，先通知插件子进程执行 `lifecycle.purge_data` 并安全清理 `data/<id>/`；
/// 2. 终止常驻子进程；
/// 3. 物理移除 `installed/<id>/` 插件包目录；
/// 4. 更新 `registry.json` 为 `NotInstalled`。
pub async fn uninstall_plugin(
    plugin_id: &str,
    purge_user_data: bool,
) -> anyhow::Result<PluginRegistryState> {
    let id = sanitize_plugin_id(plugin_id);
    if !is_valid_plugin_id(&id) {
        bail!("非法插件 ID: {plugin_id}");
    }

    if purge_user_data && installed_plugin_manifest(&id).is_some() {
        let _ = crate::plugin_runner::call_plugin_rpc_allow_disabled::<serde_json::Value>(
            &id,
            "lifecycle.purge_data",
            json!({}),
            Duration::from_secs(5),
        )
        .await;
    }

    crate::plugin_runner::stop_plugin_worker(&id).await;
    crate::plugin_runner::clear_plugin_sync_caches(&id);

    let installed_root = crate::paths::default_plugins_installed_dir();
    let inst_dir = crate::paths::default_plugin_installed_dir(&id);
    if inst_dir.exists() {
        remove_managed_subdir_safely(&installed_root, &inst_dir)?;
    }

    let rollback_root = crate::paths::default_plugins_rollback_dir();
    let rb_dir = crate::paths::default_plugin_rollback_dir(&id);
    if rb_dir.exists() {
        let _ = remove_managed_subdir_safely(&rollback_root, &rb_dir);
    }

    if purge_user_data {
        let data_root = crate::paths::default_plugins_data_dir();
        let data_dir = crate::paths::default_plugin_data_dir(&id);
        if data_dir.exists() {
            let _ = remove_managed_subdir_safely(&data_root, &data_dir);
        }
        if id == "gemini" {
            let legacy_gem = crate::paths::default_gemini_plugin_accounts_path();
            if legacy_gem.is_file() {
                let _ = std::fs::remove_file(legacy_gem);
            }
        }
    }

    let next_reg = {
        let _guard = state_lock().lock().ok();
        let mut reg = load_registry_unlocked();
        reg.plugins.insert(
            id,
            PluginRegistryRecord {
                state: PluginLifecycleState::NotInstalled,
                version: None,
                source: None,
                installed_at: None,
                updated_at: Utc::now().timestamp(),
            },
        );
        save_registry_unlocked(&reg)?;
        reg
    };

    Ok(next_reg)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginCatalogItem {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub host_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_available: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_host_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_host_version: Option<String>,
    pub host_compatibility: PluginHostCompatibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_latest_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compatible_install_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changelog_zh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changelog_en: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_tag: Option<String>,
    pub official: bool,
    pub source_label: String,
    pub state: PluginLifecycleState,
    pub has_legacy_data: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_size_bytes: Option<u64>,
    pub download_available: bool,
    pub ui_mode: PluginUiMode,
    pub summary_zh: String,
    pub summary_en: String,
    pub capabilities_zh: Vec<String>,
    pub capabilities_en: Vec<String>,
    pub supported_platforms: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_svg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<PluginPackageManifest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_at: Option<i64>,
    pub host_client: HostClientDetection,
    pub runtime: PluginRuntimeSummary,
}

fn load_installed_icon_svg(manifest: &PluginPackageManifest) -> Option<String> {
    let rel = manifest.icon.as_deref().unwrap_or("icon.svg").trim();
    let p = std::path::Path::new(rel);
    if rel.is_empty()
        || rel.contains('\\')
        || p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        return None;
    }
    let inst_dir = crate::paths::default_plugin_installed_dir(&manifest.id);
    let icon_path = inst_dir.join(p);
    let canon_root = inst_dir.canonicalize().ok()?;
    let canon_icon = icon_path.canonicalize().ok()?;
    if !canon_icon.starts_with(&canon_root) {
        return None;
    }
    std::fs::read_to_string(canon_icon)
        .ok()
        .filter(|s| s.contains("<svg"))
}

fn legacy_placeholder_meta(
    id: &str,
) -> Option<(&'static str, &'static str, &'static str, &'static str, Vec<String>)> {
    match id {
        "codex" => Some((
            "Codex",
            "OpenAI",
            "OpenAI Codex / ChatGPT Desktop 多官方账号、第三方 API 供应商切换、每模型窗口与多开插件。",
            "OpenAI Codex / ChatGPT Desktop multi-account OAuth, relay switching & multi-instance plugin.",
            vec![
                "macOS".to_string(),
                "Windows".to_string(),
                "Linux".to_string(),
            ],
        )),
        "antigravity" => Some((
            "Antigravity",
            "Google DeepMind",
            "Google Antigravity 桌面版与 IDE 多账号 OAuth、5h/7d 配额、热切号与设备指纹隔离插件。",
            "Google Antigravity Desktop & IDE multi-account OAuth, 5h/7d quota & hot-switch plugin.",
            vec![
                "macOS".to_string(),
                "Windows".to_string(),
                "Linux".to_string(),
            ],
        )),
        "gemini" => Some((
            "Gemini",
            "Google",
            "Google Gemini 原生客户端与内置 Code Mode 多账号 OAuth、独立 5h/7d 额度、原生切号、ProxyBridge 免 TUN 代理、MCP 与 Skills 插件。",
            "Google Gemini native client & built-in Code Mode multi-account OAuth, independent 5h/7d quota, encrypted session switch, ProxyBridge & MCP/Skills plugin.",
            vec![
                "macOS".to_string(),
                "Windows".to_string(),
                "Linux".to_string(),
            ],
        )),
        _ => None,
    }
}

/// 合并本机已安装插件、缓存的远程仓库目录以及检测到本地存量数据的待恢复条目（零阻塞主线程）。
pub fn inspect_plugin_catalog() -> Vec<PluginCatalogItem> {
    let reg = load_plugin_registry();
    let installed_list = all_installed_plugin_manifests();
    let remote_list = load_cached_remote_catalog();
    let platform = current_platform_target();

    let mut ordered_ids: Vec<String> = Vec::new();
    for m in &installed_list {
        ordered_ids.push(m.id.clone());
    }
    for r in &remote_list {
        if !ordered_ids.contains(&r.entry.id) {
            ordered_ids.push(r.entry.id.clone());
        }
    }
    // 若冷启动尚未拉取远程目录（remote_list 为空），展示全部官方服务商插件占位卡片（Codex / Antigravity / Gemini），
    // 避免首次安装或老版本升级后在远程目录返回前遗漏 Gemini；已有远程目录时仍仅补全检测到存量数据或 registry 记录的条目。
    let show_all_official_placeholders = remote_list.is_empty();
    for id in KNOWN_OFFICIAL_PLUGIN_IDS {
        if !ordered_ids.iter().any(|x| x == id)
            && (show_all_official_placeholders
                || has_legacy_or_saved_plugin_data(id)
                || reg.plugins.contains_key(id))
        {
            ordered_ids.push(id.to_string());
        }
    }

    let mut out = Vec::with_capacity(ordered_ids.len());
    for id in ordered_ids {
        let inst_opt = installed_list.iter().find(|m| m.id == id).cloned();
        let rem_opt = remote_list.iter().find(|r| r.entry.id == id);
        let rec_opt = reg.plugins.get(&id);
        let has_legacy_data = has_legacy_or_saved_plugin_data(&id);

        if let Some(manifest) = inst_opt {
            let state = match rec_opt.map(|r| r.state) {
                Some(PluginLifecycleState::Disabled) => PluginLifecycleState::Disabled,
                _ => PluginLifecycleState::Enabled,
            };
            let remote_ver = rem_opt.map(|r| r.entry.version.clone());
            let (host_compatibility, resolved_rel) = match rem_opt {
                Some(r) => {
                    resolve_compatible_remote_release_for_host(&r.entry, HOST_VERSION, platform)
                }
                None => (
                    evaluate_host_compatibility(
                        HOST_VERSION,
                        PLUGIN_API_VERSION,
                        manifest.api_version,
                        manifest.min_host_version.as_deref(),
                        manifest.max_host_version.as_deref(),
                    ),
                    None,
                ),
            };
            let update_available = resolved_rel
                .as_ref()
                .filter(|rel| {
                    compare_semver_newer(&manifest.version, &rel.version)
                        && rel.resolve_package(platform).is_some()
                })
                .map(|rel| rel.version.clone());
            let blocked_latest_version = rem_opt
                .filter(|r| {
                    !host_compatibility.is_compatible()
                        && compare_semver_newer(&manifest.version, &r.entry.version)
                })
                .map(|r| r.entry.version.clone());
            let compatible_install_version = update_available.clone();
            let rollback_version = rollback_plugin_manifest(&id).map(|m| m.version);
            let pkg_asset = resolved_rel
                .as_ref()
                .and_then(|rel| rel.resolve_package(platform))
                .or_else(|| rem_opt.and_then(|r| r.entry.resolve_package(platform)));

            // 若有可升级或被主体版本阻断的远程新版，优先展示该新版的更新说明，否则展示当前已装版本的说明
            let (changelog_zh, changelog_en, release_tag) = if update_available.is_some() {
                let rel = resolved_rel.as_ref();
                (
                    rel.and_then(|r| r.changelog_zh.clone())
                        .or_else(|| manifest.changelog_zh.clone()),
                    rel.and_then(|r| r.changelog_en.clone())
                        .or_else(|| manifest.changelog_en.clone()),
                    rel.and_then(|r| r.release_tag.clone())
                        .or_else(|| manifest.release_tag.clone()),
                )
            } else if blocked_latest_version.is_some() {
                (
                    rem_opt
                        .and_then(|r| r.entry.changelog_zh.clone())
                        .or_else(|| manifest.changelog_zh.clone()),
                    rem_opt
                        .and_then(|r| r.entry.changelog_en.clone())
                        .or_else(|| manifest.changelog_en.clone()),
                    rem_opt
                        .and_then(|r| r.entry.release_tag.clone())
                        .or_else(|| manifest.release_tag.clone()),
                )
            } else {
                (
                    manifest.changelog_zh.clone(),
                    manifest.changelog_en.clone(),
                    manifest.release_tag.clone(),
                )
            };

            // 仅依据受信任安装来源与官方源标记判定 official，禁止信任第三方 index.json 自声明的 entry.official
            let official = match rec_opt.and_then(|r| r.source.as_deref()) {
                Some(src) => src == "official",
                None => rem_opt
                    .map(|r| r.official_source)
                    .unwrap_or_else(|| KNOWN_OFFICIAL_PLUGIN_IDS.contains(&id.as_str())),
            };
            let source_label = rec_opt
                .and_then(|r| r.source.clone())
                .or_else(|| rem_opt.map(|r| r.source_name.clone()))
                .unwrap_or_else(|| "local".to_string());
            let icon_svg = load_installed_icon_svg(&manifest);
            let host_client = crate::plugin_runner::cached_host_detection(&id).unwrap_or_default();
            let runtime = crate::plugin_runner::cached_runtime_summary(&id).unwrap_or_default();

            out.push(PluginCatalogItem {
                id: id.clone(),
                name: manifest.name.clone(),
                vendor: manifest.vendor.clone(),
                version: manifest.version.clone(),
                host_version: HOST_VERSION.to_string(),
                remote_version: remote_ver,
                update_available,
                min_host_version: manifest.min_host_version.clone(),
                max_host_version: manifest.max_host_version.clone(),
                host_compatibility,
                blocked_latest_version,
                compatible_install_version,
                rollback_version,
                changelog_zh,
                changelog_en,
                release_tag,
                official,
                source_label,
                state,
                has_legacy_data,
                package_size_bytes: pkg_asset.and_then(|p| p.size_bytes),
                download_available: pkg_asset.is_some(),
                ui_mode: manifest.ui_mode,
                summary_zh: manifest.summary_zh.clone(),
                summary_en: manifest.summary_en.clone(),
                capabilities_zh: manifest.capabilities_zh.clone(),
                capabilities_en: manifest.capabilities_en.clone(),
                supported_platforms: manifest.supported_platforms.clone(),
                icon_svg,
                manifest: Some(manifest),
                installed_at: rec_opt.and_then(|r| r.installed_at),
                host_client,
                runtime,
            });
        } else if let Some(rem) = rem_opt {
            let (host_compatibility, resolved_rel) =
                resolve_compatible_remote_release_for_host(&rem.entry, HOST_VERSION, platform);
            let pkg_asset = resolved_rel
                .as_ref()
                .and_then(|rel| rel.resolve_package(platform));
            let blocked_latest_version =
                (!host_compatibility.is_compatible()).then(|| rem.entry.version.clone());
            let compatible_install_version = resolved_rel
                .as_ref()
                .filter(|rel| rel.resolve_package(platform).is_some())
                .map(|rel| rel.version.clone());
            let display_ver = compatible_install_version
                .clone()
                .unwrap_or_else(|| rem.entry.version.clone());
            let min_host_version = resolved_rel
                .as_ref()
                .and_then(|r| r.min_host_version.clone())
                .or_else(|| rem.entry.min_host_version.clone());
            let max_host_version = resolved_rel
                .as_ref()
                .and_then(|r| r.max_host_version.clone())
                .or_else(|| rem.entry.max_host_version.clone());
            let changelog_zh = resolved_rel
                .as_ref()
                .and_then(|r| r.changelog_zh.clone())
                .or_else(|| rem.entry.changelog_zh.clone());
            let changelog_en = resolved_rel
                .as_ref()
                .and_then(|r| r.changelog_en.clone())
                .or_else(|| rem.entry.changelog_en.clone());
            let release_tag = resolved_rel
                .as_ref()
                .and_then(|r| r.release_tag.clone())
                .or_else(|| rem.entry.release_tag.clone());

            out.push(PluginCatalogItem {
                id: rem.entry.id.clone(),
                name: rem.entry.name.clone(),
                vendor: rem.entry.vendor.clone(),
                version: display_ver,
                host_version: HOST_VERSION.to_string(),
                remote_version: Some(rem.entry.version.clone()),
                update_available: None,
                min_host_version,
                max_host_version,
                host_compatibility,
                blocked_latest_version,
                compatible_install_version,
                rollback_version: None,
                changelog_zh,
                changelog_en,
                release_tag,
                official: rem.official_source,
                source_label: rem.source_name.clone(),
                state: PluginLifecycleState::NotInstalled,
                has_legacy_data,
                package_size_bytes: pkg_asset.and_then(|p| p.size_bytes),
                download_available: pkg_asset.is_some(),
                ui_mode: if rem.entry.id == "codex" {
                    PluginUiMode::CodexNative
                } else {
                    PluginUiMode::Standard
                },
                summary_zh: rem.entry.summary_zh.clone(),
                summary_en: rem.entry.summary_en.clone(),
                capabilities_zh: rem.entry.capabilities_zh.clone(),
                capabilities_en: rem.entry.capabilities_en.clone(),
                supported_platforms: rem.entry.supported_platforms.clone(),
                icon_svg: None,
                manifest: None,
                installed_at: None,
                host_client: HostClientDetection::default(),
                runtime: PluginRuntimeSummary::default(),
            });
        } else if let Some((name, vendor, sum_zh, sum_en, platforms)) =
            legacy_placeholder_meta(&id)
        {
            out.push(PluginCatalogItem {
                id: id.clone(),
                name: name.to_string(),
                vendor: vendor.to_string(),
                version: HOST_VERSION.to_string(),
                host_version: HOST_VERSION.to_string(),
                remote_version: None,
                update_available: None,
                min_host_version: Some(HOST_VERSION.to_string()),
                max_host_version: None,
                host_compatibility: PluginHostCompatibility::Compatible,
                blocked_latest_version: None,
                compatible_install_version: None,
                rollback_version: None,
                changelog_zh: None,
                changelog_en: None,
                release_tag: None,
                official: true,
                source_label: "Swivox Official (aurorax-neo/swivox)".to_string(),
                state: PluginLifecycleState::NotInstalled,
                has_legacy_data,
                package_size_bytes: None,
                download_available: false,
                ui_mode: if id == "codex" {
                    PluginUiMode::CodexNative
                } else {
                    PluginUiMode::Standard
                },
                summary_zh: sum_zh.to_string(),
                summary_en: sum_en.to_string(),
                capabilities_zh: Vec::new(),
                capabilities_en: Vec::new(),
                supported_platforms: platforms,
                icon_svg: None,
                manifest: None,
                installed_at: None,
                host_client: HostClientDetection::default(),
                runtime: PluginRuntimeSummary::default(),
            });
        }
    }

    out
}

/// 收集所有处于 `Enabled` 状态的非内置协议插件提供的点灯人账号缓存。
pub fn collect_enabled_external_lamplighter_accounts() -> Vec<PluginLamplighterAccount> {
    let mut out = Vec::new();
    for manifest in enabled_plugin_manifests() {
        if manifest.id == "codex" {
            continue;
        }
        if manifest.features.lamplighter.is_some() {
            out.extend(crate::plugin_runner::cached_lamplighter_accounts_for_plugin(
                &manifest.id,
            ));
        }
    }
    out
}

/// 收集所有已安装外部插件向「AI Agent 缓存清理」声明的缓存目录。
pub fn collect_installed_external_cache_roots() -> Vec<PluginCacheRootSpec> {
    let mut out = Vec::new();
    for manifest in all_installed_plugin_manifests() {
        if manifest.id == "codex" {
            continue;
        }
        out.extend(crate::plugin_runner::cached_plugin_cache_roots(&manifest.id));
    }
    out
}
