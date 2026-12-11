//! 服务商插件生命周期管理后端命令层（枚举、安装、开启/关闭、卸载）。

use serde::Serialize;
use swivox_core::plugin_registry::{
    PluginCatalogItem, inspect_plugin_catalog, install_plugin, set_plugin_enabled, uninstall_plugin,
};

use crate::commands::{CommandResult, ToolsPayload, list_tools};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginCatalogPayload {
    pub plugins: Vec<PluginCatalogItem>,
    pub tools_payload: ToolsPayload,
}

fn ok(message: impl Into<String>, payload: PluginCatalogPayload) -> CommandResult<PluginCatalogPayload> {
    CommandResult {
        status: "ok".to_string(),
        message: message.into(),
        payload,
    }
}

fn failed(message: impl Into<String>, payload: PluginCatalogPayload) -> CommandResult<PluginCatalogPayload> {
    CommandResult {
        status: "failed".to_string(),
        message: message.into(),
        payload,
    }
}

fn build_catalog_payload() -> PluginCatalogPayload {
    crate::ensure_builtin_plugins_registered();
    PluginCatalogPayload {
        plugins: inspect_plugin_catalog(),
        tools_payload: list_tools().payload,
    }
}

pub fn list_provider_plugins() -> CommandResult<PluginCatalogPayload> {
    ok("已加载服务商插件目录。", build_catalog_payload())
}

pub fn install_provider_plugin(
    plugin_id: &str,
    tokio_handle: Option<&tokio::runtime::Handle>,
) -> CommandResult<PluginCatalogPayload> {
    crate::ensure_builtin_plugins_registered();
    match install_plugin(plugin_id, tokio_handle) {
        Ok(_) => {
            if plugin_id.trim().eq_ignore_ascii_case("codex") {
                crate::auto_takeover::apply_enabled(crate::auto_takeover::is_enabled());
            }
            let payload = build_catalog_payload();
            let display_name = payload
                .plugins
                .iter()
                .find(|p| p.descriptor.id.eq_ignore_ascii_case(plugin_id.trim()))
                .map(|p| p.descriptor.name)
                .unwrap_or(plugin_id);
            ok(
                format!("已安装并启用「{display_name}」服务商插件。"),
                payload,
            )
        }
        Err(err) => failed(err.to_string(), build_catalog_payload()),
    }
}

pub fn set_provider_plugin_enabled(
    plugin_id: &str,
    enabled: bool,
    tokio_handle: Option<&tokio::runtime::Handle>,
) -> CommandResult<PluginCatalogPayload> {
    crate::ensure_builtin_plugins_registered();
    match set_plugin_enabled(plugin_id, enabled, tokio_handle) {
        Ok(_) => {
            if plugin_id.trim().eq_ignore_ascii_case("codex") {
                crate::auto_takeover::apply_enabled(crate::auto_takeover::is_enabled());
            }
            let payload = build_catalog_payload();
            let display_name = payload
                .plugins
                .iter()
                .find(|p| p.descriptor.id.eq_ignore_ascii_case(plugin_id.trim()))
                .map(|p| p.descriptor.name)
                .unwrap_or(plugin_id);
            let msg = if enabled {
                format!("已开启「{display_name}」插件。")
            } else {
                format!("已关闭「{display_name}」插件（本地账号与配置已安全保留，点灯人与后台守护已暂停）。")
            };
            ok(msg, payload)
        }
        Err(err) => failed(err.to_string(), build_catalog_payload()),
    }
}

pub fn uninstall_provider_plugin(
    plugin_id: &str,
    purge_user_data: bool,
) -> CommandResult<PluginCatalogPayload> {
    crate::ensure_builtin_plugins_registered();
    match uninstall_plugin(plugin_id, purge_user_data) {
        Ok(_) => {
            if plugin_id.trim().eq_ignore_ascii_case("codex") {
                crate::auto_takeover::stop_supervisor();
            }
            let payload = build_catalog_payload();
            let display_name = payload
                .plugins
                .iter()
                .find(|p| p.descriptor.id.eq_ignore_ascii_case(plugin_id.trim()))
                .map(|p| p.descriptor.name)
                .unwrap_or(plugin_id);
            let msg = if purge_user_data {
                format!("已卸载「{display_name}」插件并清理其在 ~/.swivox 下的本地账号数据。")
            } else {
                format!("已卸载「{display_name}」插件（本地账号数据已保留，后续重装可无缝恢复）。")
            };
            ok(msg, payload)
        }
        Err(err) => failed(err.to_string(), build_catalog_payload()),
    }
}
