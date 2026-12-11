//! 插件中心（Plugin Center）生命周期与仓库源管理后端命令层：
//! 支持官方仓库（`aurorax-neo/swivox` Release / 分支索引）按需下载与升级、第三方 `.zip` URL / 本地路径离线安装、
//! 自定义插件源（`sources.json`）增删及插件子进程启停与卸载。

use std::path::Path;

use serde::Serialize;
use swivox_core::plugin_installer::{
    PluginSourceConfig, delete_plugin_source, install_plugin_from_catalog,
    install_plugin_from_local_path, install_plugin_from_url, load_plugin_sources,
    refresh_remote_plugin_catalog, upsert_plugin_source,
};
use swivox_core::plugin_registry::{
    PluginCatalogItem, inspect_plugin_catalog, set_plugin_enabled, uninstall_plugin,
};
use swivox_core::plugin_runner::{sync_all_enabled_plugins_status, sync_single_plugin_caches};

use crate::commands::{CommandResult, ToolsPayload, list_tools};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginCatalogPayload {
    pub plugins: Vec<PluginCatalogItem>,
    pub sources: Vec<PluginSourceConfig>,
    pub tools_payload: ToolsPayload,
}

fn ok(
    message: impl Into<String>,
    payload: PluginCatalogPayload,
) -> CommandResult<PluginCatalogPayload> {
    CommandResult {
        status: "ok".to_string(),
        message: message.into(),
        payload,
    }
}

fn failed(
    message: impl Into<String>,
    payload: PluginCatalogPayload,
) -> CommandResult<PluginCatalogPayload> {
    CommandResult {
        status: "failed".to_string(),
        message: message.into(),
        payload,
    }
}

pub fn build_catalog_payload() -> PluginCatalogPayload {
    PluginCatalogPayload {
        plugins: inspect_plugin_catalog(),
        sources: load_plugin_sources(),
        tools_payload: list_tools().payload,
    }
}

pub fn list_provider_plugins() -> CommandResult<PluginCatalogPayload> {
    ok("已加载插件中心目录。", build_catalog_payload())
}

/// 异步刷新所有已开启插件的 `--stdio-rpc` 运行摘要，并拉取远程/本地仓库插件索引。
pub async fn refresh_provider_plugins_catalog(
    fetch_remote_index: bool,
) -> CommandResult<PluginCatalogPayload> {
    let mut remote_warn: Option<String> = None;
    if fetch_remote_index
        && let Err(err) = refresh_remote_plugin_catalog(true).await
    {
        remote_warn = Some(err.to_string());
    }
    sync_all_enabled_plugins_status().await;
    let payload = build_catalog_payload();
    match remote_warn {
        Some(warn) => failed(format!("插件状态已刷新，但拉取远程仓库索引失败：{warn}"), payload),
        None => ok("已刷新插件中心目录与运行状态。", payload),
    }
}

/// 从官方或已添加的第三方插件仓库目录下载安装（或升级）指定插件。
pub async fn install_catalog_provider_plugin(
    plugin_id: String,
) -> CommandResult<PluginCatalogPayload> {
    let trimmed = plugin_id.trim().to_string();
    match install_plugin_from_catalog(&trimmed, None).await {
        Ok(manifest) => {
            sync_single_plugin_caches(&manifest.id).await;
            if manifest.id == "codex" {
                crate::auto_takeover::apply_enabled(crate::auto_takeover::is_enabled());
            }
            let payload = build_catalog_payload();
            ok(
                format!(
                    "已下载安装并启用「{}」(v{}) 插件。",
                    manifest.name, manifest.version
                ),
                payload,
            )
        }
        Err(err) => failed(format!("{err:#}"), build_catalog_payload()),
    }
}

/// 通过直接 `.zip` HTTPS / `file://` URL 安装第三方插件包。
pub async fn install_third_party_plugin_url(
    url: String,
    expected_sha256: Option<String>,
) -> CommandResult<PluginCatalogPayload> {
    match install_plugin_from_url(&url, expected_sha256.as_deref(), "url").await {
        Ok(manifest) => {
            sync_single_plugin_caches(&manifest.id).await;
            if manifest.id == "codex" {
                crate::auto_takeover::apply_enabled(crate::auto_takeover::is_enabled());
            }
            let payload = build_catalog_payload();
            ok(
                format!(
                    "已从 URL 安装并启用「{}」(v{}) 插件。",
                    manifest.name, manifest.version
                ),
                payload,
            )
        }
        Err(err) => failed(format!("{err:#}"), build_catalog_payload()),
    }
}

/// 从本地 `.zip` 文件或包含 `plugin.json` 的目录离线安装第三方插件包。
pub async fn install_third_party_plugin_path(
    path: &Path,
) -> CommandResult<PluginCatalogPayload> {
    match install_plugin_from_local_path(path) {
        Ok(manifest) => {
            sync_single_plugin_caches(&manifest.id).await;
            if manifest.id == "codex" {
                crate::auto_takeover::apply_enabled(crate::auto_takeover::is_enabled());
            }
            let payload = build_catalog_payload();
            ok(
                format!(
                    "已从本地包安装并启用「{}」(v{}) 插件。",
                    manifest.name, manifest.version
                ),
                payload,
            )
        }
        Err(err) => failed(format!("{err:#}"), build_catalog_payload()),
    }
}

pub async fn set_provider_plugin_enabled(
    plugin_id: String,
    enabled: bool,
) -> CommandResult<PluginCatalogPayload> {
    let trimmed = plugin_id.trim().to_string();
    match set_plugin_enabled(&trimmed, enabled).await {
        Ok(_) => {
            if enabled {
                sync_single_plugin_caches(&trimmed).await;
            }
            if trimmed.eq_ignore_ascii_case("codex") {
                if enabled {
                    crate::auto_takeover::apply_enabled(crate::auto_takeover::is_enabled());
                } else {
                    crate::auto_takeover::stop_supervisor();
                }
            }
            let payload = build_catalog_payload();
            let display_name = payload
                .plugins
                .iter()
                .find(|p| p.id.eq_ignore_ascii_case(&trimmed))
                .map(|p| p.name.clone())
                .unwrap_or(trimmed);
            let msg = if enabled {
                format!("已开启「{display_name}」插件。")
            } else {
                format!(
                    "已关闭「{display_name}」插件（插件子进程已停止，本地账号与配置已安全保留）。"
                )
            };
            ok(msg, payload)
        }
        Err(err) => failed(format!("{err:#}"), build_catalog_payload()),
    }
}

pub async fn uninstall_provider_plugin(
    plugin_id: String,
    purge_user_data: bool,
) -> CommandResult<PluginCatalogPayload> {
    let trimmed = plugin_id.trim().to_string();
    let display_before = inspect_plugin_catalog()
        .into_iter()
        .find(|p| p.id.eq_ignore_ascii_case(&trimmed))
        .map(|p| p.name)
        .unwrap_or_else(|| trimmed.clone());

    match uninstall_plugin(&trimmed, purge_user_data).await {
        Ok(_) => {
            if trimmed.eq_ignore_ascii_case("codex") {
                crate::auto_takeover::stop_supervisor();
            }
            let payload = build_catalog_payload();
            let msg = if purge_user_data {
                format!(
                    "已卸载「{display_before}」插件并清理其在 ~/.swivox 下的本地账号数据。"
                )
            } else {
                format!(
                    "已卸载「{display_before}」插件（本地账号数据已保留，后续重新下载安装可自动恢复）。"
                )
            };
            ok(msg, payload)
        }
        Err(err) => failed(format!("{err:#}"), build_catalog_payload()),
    }
}

pub async fn add_custom_plugin_source(
    name: String,
    index_url: String,
) -> CommandResult<PluginCatalogPayload> {
    match upsert_plugin_source(&name, &index_url) {
        Ok(_) => {
            let _ = refresh_remote_plugin_catalog(true).await;
            ok(
                format!("已添加插件仓库源「{}」并刷新目录。", name.trim()),
                build_catalog_payload(),
            )
        }
        Err(err) => failed(format!("{err:#}"), build_catalog_payload()),
    }
}

pub async fn delete_custom_plugin_source(
    source_id: String,
) -> CommandResult<PluginCatalogPayload> {
    match delete_plugin_source(&source_id) {
        Ok(_) => {
            let _ = refresh_remote_plugin_catalog(true).await;
            ok("已移除自定义插件仓库源。", build_catalog_payload())
        }
        Err(err) => failed(format!("{err:#}"), build_catalog_payload()),
    }
}
