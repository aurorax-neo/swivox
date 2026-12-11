//! 服务商插件注册中心与本地持久化生命周期管理（`~/.swivox/plugins/`）。
//!
//! 职责：
//! 1. 维护内存中已注册的 `ProviderPlugin` 实例列表（支持按 ID 查询、枚举、调用生命周期钩子）；
//! 2. 持久化每个插件的 `PluginLifecycleState`（`NotInstalled` / `Enabled` / `Disabled`）至
//!    `~/.swivox/plugins/registry.json`，并在安装时落盘 `~/.swivox/plugins/<id>/manifest.json`；
//! 3. 兼容老版本无感迁移：当 `registry.json` 尚未创建时，只读探测本机是否已有存量 Codex / Antigravity / Gemini
//!    账号或自定义配置；有则自动推导为 `Enabled`，全新空目录则全部推导为 `NotInstalled`（纯空壳起步）。

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use anyhow::{Context, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use swivox_plugin_api::{
    HostClientDetection, InstalledPluginManifest, PluginCacheRootSpec, PluginDescriptor,
    PluginLamplighterAccount, PluginLifecycleState, PluginRuntimeSummary, ProviderPlugin,
};

pub const BUILTIN_PLUGIN_IDS: [&str; 3] = ["codex", "antigravity", "gemini"];

static REGISTERED_PLUGINS: OnceLock<RwLock<Vec<Arc<dyn ProviderPlugin>>>> = OnceLock::new();
static REGISTRY_STATE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn plugins_slot() -> &'static RwLock<Vec<Arc<dyn ProviderPlugin>>> {
    REGISTERED_PLUGINS.get_or_init(|| RwLock::new(Vec::new()))
}

fn state_lock() -> &'static Mutex<()> {
    REGISTRY_STATE_LOCK.get_or_init(|| Mutex::new(()))
}

thread_local! {
    static TEST_REGISTRY_PATH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// 仅供测试在当前线程隔离 `registry.json` 路径。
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

fn effective_plugin_workspace_dir(plugin_id: &str) -> PathBuf {
    if let Some(reg) = TEST_REGISTRY_PATH.with(|slot| slot.borrow().clone())
        && let Some(parent) = reg.parent()
    {
        return parent.join(sanitize_plugin_id(plugin_id));
    }
    crate::paths::default_plugin_workspace_dir(plugin_id)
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

/// 幂等注册一个服务商插件实例（按 `descriptor().id` 去重）。
pub fn register_provider_plugin(plugin: Arc<dyn ProviderPlugin>) {
    let id = plugin.descriptor().id;
    let Ok(mut guard) = plugins_slot().write() else {
        return;
    };
    if let Some(existing) = guard.iter_mut().find(|p| p.descriptor().id == id) {
        *existing = plugin;
    } else {
        guard.push(plugin);
    }
}

pub fn registered_plugins() -> Vec<Arc<dyn ProviderPlugin>> {
    plugins_slot()
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn find_registered_plugin(plugin_id: &str) -> Option<Arc<dyn ProviderPlugin>> {
    let target = plugin_id.trim();
    plugins_slot()
        .read()
        .ok()?
        .iter()
        .find(|p| p.descriptor().id.eq_ignore_ascii_case(target))
        .cloned()
}

/// 当 `registry.json` 尚未创建时，根据存量用户数据只读推导初始生命周期状态：
/// - 存量老用户升级（已有账号或自定义供应商配置） -> 自动推导为 `Enabled`
/// - 全新安装（无任何历史服务商配置） -> 全部推导为 `NotInstalled`
fn infer_initial_registry_state() -> PluginRegistryState {
    let now = Utc::now().timestamp();
    let mut plugins = BTreeMap::new();

    let has_codex_data = has_legacy_codex_user_data();
    let has_ag_data = has_legacy_antigravity_user_data();
    let has_gemini_data = has_existing_gemini_plugin_data();

    for (id, should_enable) in [
        ("codex", has_codex_data),
        ("antigravity", has_ag_data),
        ("gemini", has_gemini_data),
    ] {
        plugins.insert(
            id.to_string(),
            PluginRegistryRecord {
                state: if should_enable {
                    PluginLifecycleState::Enabled
                } else {
                    PluginLifecycleState::NotInstalled
                },
                installed_at: should_enable.then_some(now),
                updated_at: now,
            },
        );
    }

    PluginRegistryState {
        schema_version: 1,
        plugins,
    }
}

fn has_legacy_codex_user_data() -> bool {
    let oa_path = crate::paths::default_official_accounts_path();
    if let Ok(raw) = std::fs::read_to_string(&oa_path)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        && val
            .get("accounts")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|arr| !arr.is_empty())
    {
        return true;
    }

    let settings_path = crate::paths::default_settings_path();
    if settings_path.is_file()
        && let Ok(raw) = std::fs::read_to_string(&settings_path)
        && !raw.trim().is_empty()
    {
        return true;
    }

    false
}

fn has_legacy_antigravity_user_data() -> bool {
    let ag_path = crate::paths::default_antigravity_state_path();
    if let Ok(raw) = std::fs::read_to_string(&ag_path)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
    {
        if val
            .get("accounts")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|arr| !arr.is_empty())
        {
            return true;
        }
        let custom_desk = val
            .get("customDesktopPath")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        let custom_ide = val
            .get("customIdePath")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        let proxy_mode = val
            .get("launchProxyMode")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("inherit")
            .trim();
        if !custom_desk.is_empty() || !custom_ide.is_empty() || proxy_mode != "inherit" {
            return true;
        }
    }
    false
}

fn has_existing_gemini_plugin_data() -> bool {
    let gemini_path = crate::paths::default_gemini_plugin_accounts_path();
    if let Ok(raw) = std::fs::read_to_string(&gemini_path)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
        && val
            .get("accounts")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|arr| !arr.is_empty())
    {
        return true;
    }
    false
}

fn load_registry_unlocked() -> PluginRegistryState {
    let path = effective_registry_path();
    if !path.is_file() {
        return infer_initial_registry_state();
    }
    let mut state: PluginRegistryState = crate::settings::load_json_state_or_quarantine(&path);
    for id in BUILTIN_PLUGIN_IDS {
        state.plugins.entry(id.to_string()).or_default();
    }
    state
}

fn save_registry_unlocked(state: &PluginRegistryState) -> anyhow::Result<()> {
    let path = effective_registry_path();
    let serialized = serde_json::to_string_pretty(state)?;
    crate::settings::atomic_write(&path, serialized.as_bytes())
        .with_context(|| format!("写入插件注册表失败: {}", path.display()))
}

/// 读取当前生效的插件注册表（当磁盘尚无 `registry.json` 时只读推导，不产生写盘副作用）。
pub fn load_plugin_registry() -> PluginRegistryState {
    let _guard = state_lock().lock().ok();
    load_registry_unlocked()
}

/// 应用启动期一次性调用：若 `registry.json` 尚不存在，将首次推导结果正式持久化落盘，
/// 防止全新空壳启动后续保存全局 `settings.json` 时把未安装的 `codex` 误判为存量升级。
pub fn ensure_plugin_registry_persisted() -> anyhow::Result<PluginRegistryState> {
    let _guard = state_lock().lock().ok();
    let path = effective_registry_path();
    if path.is_file() {
        return Ok(load_registry_unlocked());
    }
    let initial = infer_initial_registry_state();
    save_registry_unlocked(&initial)?;
    for (id, rec) in &initial.plugins {
        if rec.state.is_installed()
            && let Some(plugin) = find_registered_plugin(id)
        {
            let _ = write_plugin_manifest_file(&plugin.descriptor(), rec.installed_at.unwrap_or(rec.updated_at));
        }
    }
    Ok(initial)
}

fn write_plugin_manifest_file(desc: &PluginDescriptor, installed_at: i64) -> anyhow::Result<()> {
    let dir = effective_plugin_workspace_dir(desc.id);
    let manifest = InstalledPluginManifest {
        id: desc.id.to_string(),
        name: desc.name.to_string(),
        vendor: desc.vendor.to_string(),
        version: desc.version.to_string(),
        installed_at,
    };
    let json = serde_json::to_string_pretty(&manifest)?;
    crate::settings::atomic_write(&dir.join("manifest.json"), json.as_bytes())
}

pub fn plugin_state(plugin_id: &str) -> PluginLifecycleState {
    let id = sanitize_plugin_id(plugin_id);
    let reg = load_plugin_registry();
    reg.plugins
        .get(&id)
        .map(|r| r.state)
        .unwrap_or(PluginLifecycleState::NotInstalled)
}

pub fn is_plugin_installed(plugin_id: &str) -> bool {
    plugin_state(plugin_id).is_installed()
}

pub fn is_plugin_enabled(plugin_id: &str) -> bool {
    plugin_state(plugin_id).is_enabled()
}

pub fn enabled_plugin_ids() -> Vec<String> {
    let reg = load_plugin_registry();
    let mut out = Vec::new();
    for id in BUILTIN_PLUGIN_IDS {
        if reg.plugins.get(id).is_some_and(|r| r.state.is_enabled()) {
            out.push(id.to_string());
        }
    }
    for (id, rec) in &reg.plugins {
        if rec.state.is_enabled() && !out.iter().any(|existing| existing == id) {
            out.push(id.clone());
        }
    }
    out
}

/// 安装并立即开启指定服务商插件。
pub fn install_plugin(
    plugin_id: &str,
    tokio_handle: Option<&tokio::runtime::Handle>,
) -> anyhow::Result<PluginRegistryState> {
    let id = sanitize_plugin_id(plugin_id);
    let plugin = find_registered_plugin(&id)
        .with_context(|| format!("未找到已注册的服务商插件：{id}"))?;
    let desc = plugin.descriptor();
    let workspace = effective_plugin_workspace_dir(&id);
    std::fs::create_dir_all(&workspace)?;

    let now = Utc::now().timestamp();
    write_plugin_manifest_file(&desc, now)?;
    plugin.on_install(&workspace)?;

    let next_state = {
        let _guard = state_lock().lock().ok();
        let mut reg = load_registry_unlocked();
        reg.plugins.insert(
            id.clone(),
            PluginRegistryRecord {
                state: PluginLifecycleState::Enabled,
                installed_at: Some(now),
                updated_at: now,
            },
        );
        save_registry_unlocked(&reg)?;
        reg
    };

    plugin.on_enable(tokio_handle)?;
    Ok(next_state)
}

/// 切换已安装服务商插件的开启 / 关闭状态。
pub fn set_plugin_enabled(
    plugin_id: &str,
    enabled: bool,
    tokio_handle: Option<&tokio::runtime::Handle>,
) -> anyhow::Result<PluginRegistryState> {
    let id = sanitize_plugin_id(plugin_id);
    let plugin = find_registered_plugin(&id)
        .with_context(|| format!("未找到已注册的服务商插件：{id}"))?;

    let next_state = {
        let _guard = state_lock().lock().ok();
        let mut reg = load_registry_unlocked();
        let rec = reg.plugins.entry(id.clone()).or_default();
        if !rec.state.is_installed() {
            bail!("插件「{}」尚未安装，请先安装后再启用。", plugin.descriptor().name);
        }
        let now = Utc::now().timestamp();
        rec.state = if enabled {
            PluginLifecycleState::Enabled
        } else {
            PluginLifecycleState::Disabled
        };
        rec.updated_at = now;
        save_registry_unlocked(&reg)?;
        reg
    };

    if enabled {
        plugin.on_enable(tokio_handle)?;
    } else {
        plugin.on_disable()?;
    }

    Ok(next_state)
}

/// 卸载指定服务商插件：先停用后台守护并移除 `manifest.json`，
/// 若 `purge_user_data == true` 再通知插件清理其在 `~/.swivox` 下的本地账号与状态文件。
pub fn uninstall_plugin(
    plugin_id: &str,
    purge_user_data: bool,
) -> anyhow::Result<PluginRegistryState> {
    let id = sanitize_plugin_id(plugin_id);
    let plugin = find_registered_plugin(&id)
        .with_context(|| format!("未找到已注册的服务商插件：{id}"))?;

    let _ = plugin.on_disable();
    let workspace = effective_plugin_workspace_dir(&id);
    let manifest_path = workspace.join("manifest.json");
    if manifest_path.is_file() {
        let _ = std::fs::remove_file(&manifest_path);
    }
    plugin.on_uninstall(&workspace, purge_user_data)?;

    let next_state = {
        let _guard = state_lock().lock().ok();
        let mut reg = load_registry_unlocked();
        let now = Utc::now().timestamp();
        reg.plugins.insert(
            id,
            PluginRegistryRecord {
                state: PluginLifecycleState::NotInstalled,
                installed_at: None,
                updated_at: now,
            },
        );
        save_registry_unlocked(&reg)?;
        reg
    };

    Ok(next_state)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginCatalogItem {
    pub descriptor: PluginDescriptor,
    pub state: PluginLifecycleState,
    pub installed_at: Option<i64>,
    pub host_client: HostClientDetection,
    pub runtime: PluginRuntimeSummary,
}

/// 枚举所有已注册服务商插件及其生命周期状态、本机客户端探测结果与运行时摘要。
pub fn inspect_plugin_catalog() -> Vec<PluginCatalogItem> {
    let reg = load_plugin_registry();
    registered_plugins()
        .into_iter()
        .map(|plugin| {
            let desc = plugin.descriptor();
            let rec = reg.plugins.get(desc.id).cloned().unwrap_or_default();
            let host_client = plugin.detect_host_installation();
            let runtime = if rec.state.is_installed() {
                plugin.runtime_summary()
            } else {
                PluginRuntimeSummary::default()
            };
            PluginCatalogItem {
                descriptor: desc,
                state: rec.state,
                installed_at: rec.installed_at,
                host_client,
                runtime,
            }
        })
        .collect()
}

/// 收集所有处于 `Enabled` 状态的外部扩展插件（如 `gemini`）提供的点灯人账号列表。
pub fn collect_enabled_external_lamplighter_accounts() -> Vec<PluginLamplighterAccount> {
    let reg = load_plugin_registry();
    let mut out = Vec::new();
    for plugin in registered_plugins() {
        let id = plugin.descriptor().id;
        // codex 与 antigravity 已有 swivox-core 内部直连路径（同样受 is_plugin_enabled 门控），跳过避免重复收集
        if matches!(id, "codex" | "antigravity") {
            continue;
        }
        if reg.plugins.get(id).is_some_and(|r| r.state.is_enabled()) {
            out.extend(plugin.collect_lamplighter_accounts());
        }
    }
    out
}

/// 委托外部扩展插件刷新指定账号的 OAuth Access Token。
pub async fn refresh_external_lamplighter_token(
    plugin_id: &str,
    raw_account_id: &str,
    force: bool,
    proxy_override: Option<&str>,
) -> anyhow::Result<Option<String>> {
    let Some(plugin) = find_registered_plugin(plugin_id) else {
        return Ok(None);
    };
    plugin
        .refresh_lamplighter_account_token(raw_account_id, force, proxy_override)
        .await
}

/// 委托外部扩展插件使用其独立服务端协议（如 `Gemini.app` 原生 `RobinService/GetUsageInfo`）拉取最新配额快照 JSON。
pub async fn fetch_external_lamplighter_quota_json(
    plugin_id: &str,
    raw_account_id: &str,
    access_token: &str,
    proxy_override: Option<&str>,
) -> anyhow::Result<Option<serde_json::Value>> {
    let Some(plugin) = find_registered_plugin(plugin_id) else {
        return Ok(None);
    };
    plugin
        .fetch_lamplighter_quota_json(raw_account_id, access_token, proxy_override)
        .await
}

/// 读取外部扩展插件本地缓存的账号配额快照 JSON。
pub fn cached_external_lamplighter_quota_json(
    plugin_id: &str,
    raw_account_id: &str,
) -> Option<serde_json::Value> {
    find_registered_plugin(plugin_id)?.cached_lamplighter_quota_json(raw_account_id)
}

/// 将点灯人最新拉取到的配额快照 JSON 回写给外部扩展插件持久化。
pub fn sync_external_lamplighter_quota_json(
    plugin_id: &str,
    raw_account_id: &str,
    quota_json: &serde_json::Value,
) {
    if let Some(plugin) = find_registered_plugin(plugin_id) {
        plugin.sync_lamplighter_quota_json(raw_account_id, quota_json);
    }
}

/// 判断持久化 `registry.json` 文件是否已在磁盘落盘（区分真实应用生命周期与未初始化插件注册表的单测环境）。
pub fn has_persisted_plugin_registry() -> bool {
    effective_registry_path().is_file()
}

/// 收集所有已安装外部插件向「AI Agent 缓存清理」声明的缓存目录。
pub fn collect_installed_external_cache_roots() -> Vec<PluginCacheRootSpec> {
    let reg = load_plugin_registry();
    let mut out = Vec::new();
    for plugin in registered_plugins() {
        let id = plugin.descriptor().id;
        if matches!(id, "codex" | "antigravity") {
            continue;
        }
        if reg.plugins.get(id).is_some_and(|r| r.state.is_installed()) {
            out.extend(plugin.cache_roots());
        }
    }
    out
}
