//! Swivox 服务商插件（Provider Plugin）核心契约与生命周期模型。
//!
//! 宿主壳层（Host Shell）、点灯人（Lamplighter）与缓存清理器仅依赖本契约交互，
//! 各服务商具体实现各自封装在独立的 `swivox-plugin-*` Crate 中。

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// 服务商插件在宿主中的三态生命周期。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum PluginLifecycleState {
    /// 未安装：不在左侧应用栏显示，不运行任何后台守护或配额轮询。
    #[default]
    NotInstalled,
    /// 已安装且开启：正常挂载工作区路由、后台守护与点灯人监控。
    Enabled,
    /// 已安装但关闭：保留全部账号与本地配置，但暂停后台守护、隐藏工作区并跳过点灯人轮询。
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

/// 服务商插件的静态描述元信息。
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

/// 本机目标客户端（如 Codex、Antigravity、`/Applications/Gemini.app`）探测结果。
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
}

/// 已安装插件的实时摘要（供左侧应用栏 Tooltip、运行绿点与插件中心卡片展示）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginRuntimeSummary {
    pub account_or_profile_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_label: Option<String>,
    pub home_dir: String,
    pub running: bool,
}

/// 插件向「AI Agent 缓存清理」贡献的可扫描缓存根目录定义。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginCacheRootSpec {
    pub id: String,
    pub title: String,
    pub path: PathBuf,
    pub cleanable: bool,
    pub note: String,
}

/// 插件向点灯人（Lamplighter）提供的标准化账号凭据快照。
#[derive(Debug, Clone)]
pub struct PluginLamplighterAccount {
    pub client_id: String,
    pub account_key: String,
    pub provider: String,
    pub email: String,
    pub note_name: Option<String>,
    pub source_kind: &'static str,
    pub raw_account_id: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub chatgpt_account_id: Option<String>,
    pub google_project_id: Option<String>,
    pub proxy_spec: Option<String>,
    pub cached_plan: Option<String>,
}

/// 插件落盘于 `~/.swivox/plugins/<id>/manifest.json` 的安装清单。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledPluginManifest {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub installed_at: i64,
}

/// 每个服务商插件必须实现的统一宿主契约。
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

    /// 向点灯人提供当前插件下的可监控账号列表（仅当插件处于 `Enabled` 状态时由宿主调用）。
    fn collect_lamplighter_accounts(&self) -> Vec<PluginLamplighterAccount> {
        Vec::new()
    }

    /// 点灯人主动配额轮询或自动点火发现 Token 临期/401 时，委托插件刷新并持久化最新 Access Token。
    async fn refresh_lamplighter_account_token(
        &self,
        _raw_account_id: &str,
        _force: bool,
        _proxy_override: Option<&str>,
    ) -> anyhow::Result<Option<String>> {
        Ok(None)
    }

    /// 点灯人主动配额轮询时，允许插件通过自身独立服务端协议（如 Gemini.app 原生 `RobinService/GetUsageInfo`）拉取最新配额快照 JSON。
    async fn fetch_lamplighter_quota_json(
        &self,
        _raw_account_id: &str,
        _access_token: &str,
        _proxy_override: Option<&str>,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        Ok(None)
    }

    /// 读取插件本地缓存的配额快照 JSON（供点灯人冷启动尚未完成首轮轮询前即时渲染卡片）。
    fn cached_lamplighter_quota_json(&self, _raw_account_id: &str) -> Option<serde_json::Value> {
        None
    }

    /// 点灯人完成一次配额查询后，将最新配额快照 JSON 回写到插件自身的账号缓存（便于账号页同步展示）。
    fn sync_lamplighter_quota_json(
        &self,
        _raw_account_id: &str,
        _quota_json: &serde_json::Value,
    ) {
    }

    /// 向「AI Agent 缓存清理」贡献该服务商的缓存目录（仅当插件已安装时由宿主调用）。
    fn cache_roots(&self) -> Vec<PluginCacheRootSpec> {
        Vec::new()
    }
}
