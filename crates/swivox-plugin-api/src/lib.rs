//! Swivox 服务商插件（Provider Plugin）跨进程包清单、JSON-RPC 2.0 协议与通用视图数据契约。
//!
//! 宿主壳层（Host Shell）、点灯人（Lamplighter）与缓存清理器仅依赖本契约与独立分发的插件包交互，
//! 本体不捆绑内置任何具体服务商插件二进制。

pub mod rpc_server;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::bail;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use rpc_server::{
    PluginRuntimeContext, StdioPluginHandler, run_stdio_rpc_main, run_stdio_rpc_with_io,
};

pub const PLUGIN_API_VERSION: u32 = 1;

/// 返回当前宿主运行的标准平台目标键（对应 `plugins/index.json` 与 `plugin.json` 的 `entrypoint` 键）。
pub fn current_platform_target() -> &'static str {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "macos-arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "macos-x64"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "windows-x64"
    }
    #[cfg(all(target_os = "windows", target_arch = "aarch64"))]
    {
        "windows-arm64"
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "linux-x64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "linux-arm64"
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "aarch64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
    )))]
    {
        "any"
    }
}

/// 严格校验插件 ID（`^[a-z0-9][a-z0-9_-]{0,47}$`），阻断路径穿越与非法文件名。
pub fn is_valid_plugin_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 48 {
        return false;
    }
    if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_')
}

/// 服务商插件在宿主中的三态生命周期。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum PluginLifecycleState {
    #[default]
    NotInstalled,
    Enabled,
    Disabled,
}

impl PluginLifecycleState {
    pub fn is_installed(self) -> bool {
        matches!(self, Self::Enabled | Self::Disabled)
    }

    pub fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotInstalled => "notInstalled",
            Self::Enabled => "enabled",
            Self::Disabled => "disabled",
        }
    }
}

/// 插件工作区 UI 渲染模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PluginUiMode {
    /// 使用宿主通用原生 GPUI 插件工作区面板（承载 `antigravity`、`gemini` 及所有第三方插件）。
    #[default]
    Standard,
    /// 仅官方 `codex` 插件使用：下载安装后解锁宿主内置的 Codex 深度定制视图组。
    CodexNative,
}

fn default_api_version() -> u32 {
    PLUGIN_API_VERSION
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginOAuthClientSpec {
    pub key: String,
    pub label_zh: String,
    pub label_en: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSwitchModeSpec {
    pub key: String,
    pub label_zh: String,
    pub label_en: String,
    #[serde(default)]
    pub primary: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginAccountsFeatureSpec {
    #[serde(default = "default_true")]
    pub oauth: bool,
    #[serde(default)]
    pub oauth_clients: Vec<PluginOAuthClientSpec>,
    #[serde(default = "default_true")]
    pub token_import: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_scan_import_label_zh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_scan_import_label_en: Option<String>,
    #[serde(default = "default_true")]
    pub export: bool,
    #[serde(default)]
    pub switch_modes: Vec<PluginSwitchModeSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLaunchTargetSpec {
    pub key: String,
    pub label_zh: String,
    pub label_en: String,
    #[serde(default)]
    pub custom_path_placeholder: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginProxySlotSpec {
    pub slot: String,
    pub label_zh: String,
    pub label_en: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLamplighterFeatureSpec {
    pub client_id: String,
    #[serde(default)]
    pub supports_ignition: bool,
    #[serde(default)]
    pub quota_groups: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginFeaturesSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts: Option<PluginAccountsFeatureSpec>,
    #[serde(default)]
    pub launch_targets: Vec<PluginLaunchTargetSpec>,
    #[serde(default)]
    pub proxy_slots: Vec<PluginProxySlotSpec>,
    #[serde(default)]
    pub mcp: bool,
    #[serde(default)]
    pub skills: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lamplighter: Option<PluginLamplighterFeatureSpec>,
}

/// 每个独立插件包根目录内的 `plugin.json` 清单。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginPackageManifest {
    #[serde(default = "default_api_version")]
    pub api_version: u32,
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_host_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub entrypoint: BTreeMap<String, String>,
    #[serde(default)]
    pub summary_zh: String,
    #[serde(default)]
    pub summary_en: String,
    #[serde(default)]
    pub capabilities_zh: Vec<String>,
    #[serde(default)]
    pub capabilities_en: Vec<String>,
    #[serde(default)]
    pub supported_platforms: Vec<String>,
    #[serde(default)]
    pub ui_mode: PluginUiMode,
    #[serde(default)]
    pub features: PluginFeaturesSpec,
}

impl PluginPackageManifest {
    pub fn validate(&self) -> anyhow::Result<()> {
        if self.api_version != PLUGIN_API_VERSION {
            bail!(
                "不支持的插件协议版本 apiVersion={}（当前宿主支持 v{}）",
                self.api_version,
                PLUGIN_API_VERSION
            );
        }
        if !is_valid_plugin_id(&self.id) {
            bail!(
                "插件 ID `{}` 非法（仅允许小写字母、数字、连字符与下划线，长度 1..=48）",
                self.id
            );
        }
        if self.name.trim().is_empty() || self.version.trim().is_empty() {
            bail!("插件清单 `name` 与 `version` 不能为空");
        }
        if self.ui_mode == PluginUiMode::CodexNative && self.id != "codex" {
            bail!("仅官方 `codex` 插件允许声明 `uiMode = \"codex_native\"`");
        }
        if let Some(ref icon_rel) = self.icon {
            let trimmed = icon_rel.trim();
            let p = Path::new(trimmed);
            if trimmed.is_empty()
                || trimmed.contains('\\')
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
                bail!("插件图标路径 `{icon_rel}` 非法（必须为包内相对路径）");
            }
        }
        if self.entrypoint.is_empty() {
            bail!("插件清单 `entrypoint` 不能为空");
        }
        for rel in self.entrypoint.values() {
            let trimmed = rel.trim();
            let p = Path::new(trimmed);
            if trimmed.is_empty()
                || trimmed.contains('\\')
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
                bail!("插件入口路径 `{rel}` 非法（必须为包内相对路径）");
            }
        }
        Ok(())
    }

    pub fn resolve_entrypoint(&self, platform_target: &str) -> Option<&str> {
        self.entrypoint
            .get(platform_target)
            .or_else(|| self.entrypoint.get("any"))
            .map(String::as_str)
    }
}

/// 判断插件声明的 `supportedPlatforms`（如 `["macOS", "Windows"]` 或 `["macos-arm64"]`）是否覆盖当前平台目标。
pub fn platform_list_supports_target(platforms: &[String], target: &str) -> bool {
    if platforms.is_empty() {
        return true;
    }
    let os_family = if target.starts_with("macos-") {
        "macos"
    } else if target.starts_with("windows-") {
        "windows"
    } else if target.starts_with("linux-") {
        "linux"
    } else {
        target
    };
    platforms.iter().any(|raw| {
        let p = raw.trim().to_ascii_lowercase();
        p == "any"
            || p == target.to_ascii_lowercase()
            || p == os_family
            || (os_family == "macos" && (p == "mac" || p == "darwin" || p == "osx"))
            || (os_family == "windows" && p == "win")
    })
}

/// 远程仓库索引（`plugins/index.json`）中的单平台下载包描述。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemotePackageAsset {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
}

/// 远程仓库索引中的单个插件条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemotePluginEntry {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    #[serde(default)]
    pub official: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_host_version: Option<String>,
    #[serde(default)]
    pub summary_zh: String,
    #[serde(default)]
    pub summary_en: String,
    #[serde(default)]
    pub capabilities_zh: Vec<String>,
    #[serde(default)]
    pub capabilities_en: Vec<String>,
    #[serde(default)]
    pub supported_platforms: Vec<String>,
    #[serde(default)]
    pub packages: BTreeMap<String, RemotePackageAsset>,
}

impl RemotePluginEntry {
    pub fn resolve_package(&self, platform_target: &str) -> Option<&RemotePackageAsset> {
        self.packages
            .get(platform_target)
            .or_else(|| self.packages.get("any"))
    }
}

/// 远程仓库目录根结构（`plugins/index.json`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteCatalogIndex {
    #[serde(default = "default_api_version")]
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub plugins: Vec<RemotePluginEntry>,
}

// ============================================================================
// JSON-RPC 2.0 帧定义
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

// ============================================================================
// 跨进程通用原生面板与点灯人 DTO
// ============================================================================

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchTargetStatus {
    pub key: String,
    pub label_zh: String,
    pub label_en: String,
    pub found: bool,
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_badge: Option<String>,
    #[serde(default)]
    pub custom_path_value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCardItem {
    pub id: String,
    pub title_zh: String,
    pub title_en: String,
    pub detail: String,
    pub status: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostClientDetection {
    pub found: bool,
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_badge: Option<String>,
    #[serde(default)]
    pub targets: Vec<LaunchTargetStatus>,
    #[serde(default)]
    pub health_cards: Vec<HealthCardItem>,
    #[serde(default)]
    pub launch_conflict: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_conflict_note_zh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_conflict_note_en: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginRuntimeSummary {
    pub account_or_profile_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_label: Option<String>,
    pub home_dir: String,
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginCacheRootSpec {
    pub id: String,
    pub title: String,
    pub path: PathBuf,
    pub cleanable: bool,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardLaunchOutcome {
    pub restarted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_applied: Option<String>,
    pub message_zh: String,
    pub message_en: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardQuotaWindowBar {
    pub id: String,
    pub short_label: String,
    pub remaining_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_active: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardQuotaGroupBar {
    pub group_id: String,
    pub display_name: String,
    #[serde(default)]
    pub windows: Vec<StandardQuotaWindowBar>,
    #[serde(default)]
    pub extra_badges: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_hint_zh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub empty_hint_en: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardAccountItem {
    pub id: String,
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default)]
    pub tier_label: String,
    /// `"good"` | `"info"` | `"warn"` | `"bad"` | `"secondary"`
    #[serde(default)]
    pub tier_tone: String,
    #[serde(default)]
    pub needs_reauth: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reauth_warning_zh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reauth_warning_en: Option<String>,
    #[serde(default)]
    pub oauth_client_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default)]
    pub extra_meta: Vec<String>,
    #[serde(default)]
    pub proxy_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_proxy_url: Option<String>,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled_reason: Option<String>,
    #[serde(default)]
    pub quota_groups: Vec<StandardQuotaGroupBar>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardCustomActionSpec {
    pub action_id: String,
    pub label_zh: String,
    pub label_en: String,
    /// `"primary"` | `"secondary"` | `"outline"` | `"danger"`
    #[serde(default)]
    pub variant: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_title_zh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_title_en: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_body_zh: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirm_body_en: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardCustomCard {
    pub id: String,
    pub title_zh: String,
    pub title_en: String,
    #[serde(default)]
    pub subtitle_zh: String,
    #[serde(default)]
    pub subtitle_en: String,
    /// `(label, tone)`
    #[serde(default)]
    pub badges: Vec<(String, String)>,
    /// `(label, value)`
    #[serde(default)]
    pub info_rows: Vec<(String, String)>,
    #[serde(default)]
    pub actions: Vec<StandardCustomActionSpec>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardAccountsSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_account_id: Option<String>,
    #[serde(default)]
    pub accounts: Vec<StandardAccountItem>,
    #[serde(default)]
    pub launch_proxy_mode: String,
    #[serde(default)]
    pub launch_proxy_url: String,
    #[serde(default)]
    pub effective_proxy_by_target: BTreeMap<String, String>,
    #[serde(default)]
    pub custom_paths_by_target: BTreeMap<String, String>,
    #[serde(default)]
    pub custom_cards: Vec<StandardCustomCard>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardOAuthStartSession {
    pub login_id: String,
    pub verification_uri: String,
    pub callback_url: String,
    pub client_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardExportResult {
    pub json: String,
    pub count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardActionResult {
    pub message_zh: String,
    pub message_en: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounts_snapshot: Option<StandardAccountsSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detect: Option<HostClientDetection>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardMcpKeyValue {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardMcpServerEntry {
    pub id: String,
    /// `"stdio"` | `"http"`
    pub transport: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<StandardMcpKeyValue>,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers: Vec<StandardMcpKeyValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub bundled_helper: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardMcpBundledPreset {
    pub preset_id: String,
    pub binary_name: String,
    pub binary_path: String,
    pub description_zh: String,
    pub description_en: String,
    pub available: bool,
    pub installed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardMcpSnapshot {
    pub config_path: String,
    #[serde(default)]
    pub servers: Vec<StandardMcpServerEntry>,
    #[serde(default)]
    pub presets: Vec<StandardMcpBundledPreset>,
    #[serde(default)]
    pub raw_json: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardSkillItem {
    pub id: String,
    pub name: String,
    pub description: String,
    pub installed: bool,
    pub enabled: bool,
    #[serde(default)]
    pub bundled: bool,
    #[serde(default)]
    pub update_available: bool,
    pub repo_key: String,
    pub repo_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_path: Option<String>,
    #[serde(default)]
    pub source_label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardSkillBackupEntry {
    pub backup_id: String,
    pub skill_id: String,
    pub skill_name: String,
    #[serde(default)]
    pub backed_up_at: String,
    #[serde(default)]
    pub created_at_ms: i64,
    #[serde(default)]
    pub backup_path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardSkillRepoEntry {
    pub owner: String,
    pub name: String,
    pub branch: String,
    #[serde(default)]
    pub subdir: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl StandardSkillRepoEntry {
    pub fn key(&self) -> String {
        let base = format!(
            "{}/{}@{}",
            self.owner.trim(),
            self.name.trim(),
            if self.branch.trim().is_empty() {
                "main"
            } else {
                self.branch.trim()
            }
        );
        if self.subdir.trim().is_empty() {
            base
        } else {
            format!("{base}:{}", self.subdir.trim())
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardSkillsSnapshot {
    pub skills_dir: String,
    pub ssot_dir: String,
    #[serde(default)]
    pub repos: Vec<StandardSkillRepoEntry>,
    #[serde(default)]
    pub skills: Vec<StandardSkillItem>,
    #[serde(default)]
    pub backups: Vec<StandardSkillBackupEntry>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// 插件向点灯人（Lamplighter）提供的标准化账号凭据快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginLamplighterAccount {
    pub client_id: String,
    pub account_key: String,
    pub provider: String,
    pub email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_name: Option<String>,
    pub source_kind: String,
    pub raw_account_id: String,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chatgpt_account_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub google_project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_spec: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_plan: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardLamplighterWindow {
    pub id: String,
    pub short_label: String,
    pub display_label: String,
    pub is_five_hour: bool,
    pub remaining_percent: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_active: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardLamplighterQuotaGroup {
    pub raw_group_key: String,
    pub source_label: String,
    #[serde(default)]
    pub windows: Vec<StandardLamplighterWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_plan: Option<String>,
    #[serde(default)]
    pub fetched_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandardLamplighterIgniteResult {
    pub model_used: String,
    pub confirmed_reset_at: i64,
    #[serde(default)]
    pub refreshed_groups: Vec<StandardLamplighterQuotaGroup>,
}

// ============================================================================
// 过渡兼容层（供 Task 1..3 渐进迁移期间保持全工作区编译通过，Task 4 移除宿主静态引用）
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginDescriptor {
    pub id: &'static str,
    pub name: &'static str,
    pub vendor: &'static str,
    pub version: &'static str,
    pub summary_zh: &'static str,
    pub summary_en: &'static str,
    pub capabilities_zh: &'static [&'static str],
    pub capabilities_en: &'static [&'static str],
    pub supported_platforms: &'static [&'static str],
    pub proxy_slots: &'static [&'static str],
    pub lamplighter_client_id: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPluginManifest {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub installed_at: i64,
}

#[async_trait]
pub trait ProviderPlugin: Send + Sync {
    fn descriptor(&self) -> PluginDescriptor;
    fn detect_host_installation(&self) -> HostClientDetection;
    fn runtime_summary(&self) -> PluginRuntimeSummary;
    fn on_install(&self, _plugin_workspace: &Path) -> anyhow::Result<()> {
        Ok(())
    }
    fn on_enable(&self, _tokio_handle: Option<&tokio::runtime::Handle>) -> anyhow::Result<()> {
        Ok(())
    }
    fn on_disable(&self) -> anyhow::Result<()> {
        Ok(())
    }
    fn on_uninstall(&self, _plugin_workspace: &Path, _purge_user_data: bool) -> anyhow::Result<()> {
        Ok(())
    }
    fn collect_lamplighter_accounts(&self) -> Vec<PluginLamplighterAccount> {
        Vec::new()
    }
    async fn refresh_lamplighter_account_token(
        &self,
        _raw_account_id: &str,
        _force: bool,
        _proxy_override: Option<&str>,
    ) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    async fn fetch_lamplighter_quota_json(
        &self,
        _raw_account_id: &str,
        _access_token: &str,
        _proxy_override: Option<&str>,
    ) -> anyhow::Result<Option<Value>> {
        Ok(None)
    }
    fn cached_lamplighter_quota_json(&self, _raw_account_id: &str) -> Option<Value> {
        None
    }
    fn sync_lamplighter_quota_json(&self, _raw_account_id: &str, _quota_json: &Value) {}
    fn cache_roots(&self) -> Vec<PluginCacheRootSpec> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    struct DummyPlugin;

    #[async_trait]
    impl crate::rpc_server::StdioPluginHandler for DummyPlugin {
        async fn handle(
            &self,
            method: &str,
            params: serde_json::Value,
            _ctx: &PluginRuntimeContext,
        ) -> anyhow::Result<serde_json::Value> {
            match method {
                "echo" => Ok(params),
                _ => anyhow::bail!("unsupported: {method}"),
            }
        }
    }

    #[test]
    fn manifest_resolves_exact_platform_then_any_fallback_and_rejects_future_api() {
        let raw = r#"{
            "apiVersion": 1,
            "id": "third-party-demo",
            "name": "Demo",
            "vendor": "Community",
            "version": "0.1.0",
            "entrypoint": { "any": "bin/run.py", "macos-arm64": "bin/demo-arm64" }
        }"#;
        let m: PluginPackageManifest = serde_json::from_str(raw).unwrap();
        m.validate().unwrap();
        assert_eq!(m.resolve_entrypoint("macos-arm64"), Some("bin/demo-arm64"));
        assert_eq!(m.resolve_entrypoint("linux-x64"), Some("bin/run.py"));

        let bad: PluginPackageManifest =
            serde_json::from_str(&raw.replace("\"apiVersion\": 1", "\"apiVersion\": 99")).unwrap();
        assert!(bad.validate().is_err());

        let bad_id: PluginPackageManifest = serde_json::from_str(
            &raw.replace("\"third-party-demo\"", "\"../escape\""),
        )
        .unwrap();
        assert!(bad_id.validate().is_err());

        // 第三方插件不得伪造 codex_native UI 模式，也不得使用绝对/越界图标路径
        let spoof_codex: PluginPackageManifest = serde_json::from_str(r#"{
            "apiVersion": 1,
            "id": "third-party-demo",
            "name": "Demo",
            "vendor": "Community",
            "version": "0.1.0",
            "uiMode": "codex_native",
            "entrypoint": { "any": "bin/run.py" }
        }"#)
        .unwrap();
        assert!(spoof_codex.validate().is_err());

        let traversal_icon: PluginPackageManifest = serde_json::from_str(r#"{
            "apiVersion": 1,
            "id": "third-party-demo",
            "name": "Demo",
            "vendor": "Community",
            "version": "0.1.0",
            "icon": "../outside.svg",
            "entrypoint": { "any": "bin/run.py" }
        }"#)
        .unwrap();
        assert!(traversal_icon.validate().is_err());

        assert!(platform_list_supports_target(
            &["macOS".to_string(), "Windows".to_string()],
            "macos-arm64"
        ));
        assert!(!platform_list_supports_target(
            &["macOS".to_string()],
            "windows-x64"
        ));
    }

    #[tokio::test]
    async fn stdio_rpc_loop_handles_concurrent_calls_errors_and_shutdown() {
        let (client_io, server_io) = tokio::io::duplex(16 * 1024);
        let (s_read, s_write) = tokio::io::split(server_io);
        let (c_read, mut c_write) = tokio::io::split(client_io);
        let ctx = PluginRuntimeContext::default();
        let server = tokio::spawn(crate::rpc_server::run_stdio_rpc_with_io(
            Arc::new(DummyPlugin),
            ctx,
            s_read,
            s_write,
        ));

        c_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"plugin.ping\",\"params\":{}}\n")
            .await
            .unwrap();
        c_write
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"echo\",\"params\":{\"ok\":true}}\n",
            )
            .await
            .unwrap();
        c_write
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"unknown.fn\",\"params\":{}}\n",
            )
            .await
            .unwrap();
        c_write
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"lifecycle.shutdown\",\"params\":{}}\n",
            )
            .await
            .unwrap();

        let mut lines = BufReader::new(c_read).lines();
        let mut resps = Vec::new();
        while let Some(line) = lines.next_line().await.unwrap() {
            resps.push(serde_json::from_str::<JsonRpcResponse>(&line).unwrap());
            if resps.len() == 4 {
                break;
            }
        }
        server.await.unwrap().unwrap();
        assert!(
            resps
                .iter()
                .any(|r| r.id == serde_json::json!(1) && r.error.is_none())
        );
        assert!(resps.iter().any(|r| {
            r.id == serde_json::json!(2) && r.result == Some(serde_json::json!({"ok": true}))
        }));
        assert!(
            resps
                .iter()
                .any(|r| r.id == serde_json::json!(3) && r.error.is_some())
        );
        assert!(
            resps
                .iter()
                .any(|r| r.id == serde_json::json!(4) && r.error.is_none())
        );
    }
}
