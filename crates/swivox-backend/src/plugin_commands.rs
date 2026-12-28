//! 插件中心（Plugin Center）生命周期与仓库源管理后端命令层：
//! 支持官方仓库（`aurorax-neo/swivox` Release / 分支索引）按需下载与升级、第三方 `.zip` URL / 本地路径离线安装、
//! 自定义插件源（`sources.json`）增删及插件子进程启停与卸载。

use std::path::Path;

use serde::Serialize;
use swivox_core::plugin_installer::{
    PluginSourceConfig, delete_plugin_source, install_plugin_from_catalog,
    install_plugin_from_local_path, install_plugin_from_url, load_plugin_sources,
    refresh_remote_plugin_catalog, rollback_installed_plugin, upsert_plugin_source,
};
use swivox_core::plugin_registry::{
    PluginCatalogItem, inspect_plugin_catalog, is_plugin_enabled, set_plugin_enabled,
    uninstall_plugin,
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

/// 异步刷新所有已开启插件的 `--stdio-rpc` 运行摘要，并拉取远程/本地仓库插件索引：
/// - `fetch_remote_index == true`：强制从线上拉取最新插件目录，失败时直接暴露真实网络错误；
/// - `fetch_remote_index == false`：缓存有效（15 分钟内且包含全部官方插件）时直接复用，缺失或过期时自动从线上拉取。
pub async fn refresh_provider_plugins_catalog(
    fetch_remote_index: bool,
) -> CommandResult<PluginCatalogPayload> {
    let remote_warn = refresh_remote_plugin_catalog(fetch_remote_index)
        .await
        .err()
        .map(|err| format!("{err:#}"));
    sync_all_enabled_plugins_status().await;
    let payload = build_catalog_payload();
    match remote_warn {
        Some(warn) => failed(format!("插件状态已刷新，但拉取远程仓库索引失败：{warn}"), payload),
        None => {
            let installed_cnt = payload
                .plugins
                .iter()
                .filter(|p| p.state.is_installed())
                .count();
            let updatable_cnt = payload
                .plugins
                .iter()
                .filter(|p| p.state.is_installed() && p.update_available.is_some())
                .count();
            let msg = if installed_cnt == 0 {
                format!(
                    "已刷新在线插件目录（共 {} 个可用插件）。",
                    payload.plugins.len()
                )
            } else if updatable_cnt > 0 {
                format!("检查更新完成：发现 {updatable_cnt} 个已安装插件可升级至新版本。")
            } else {
                "检查更新完成：所有已安装插件均为最新版本。".to_string()
            };
            ok(msg, payload)
        }
    }
}

/// 从官方或已添加的第三方插件仓库目录下载安装（或升级）指定插件。
pub async fn install_catalog_provider_plugin(
    plugin_id: String,
) -> CommandResult<PluginCatalogPayload> {
    let trimmed = plugin_id.trim().to_string();
    match install_plugin_from_catalog(&trimmed, None).await {
        Ok(manifest) => {
            let enabled = is_plugin_enabled(&manifest.id);
            if enabled {
                sync_single_plugin_caches(&manifest.id).await;
                if manifest.id == "codex" {
                    crate::auto_takeover::apply_enabled(crate::auto_takeover::is_enabled());
                }
            }
            let payload = build_catalog_payload();
            let msg = if enabled {
                format!(
                    "已下载安装并启用「{}」(v{}) 插件。",
                    manifest.name, manifest.version
                )
            } else {
                format!(
                    "已将「{}」插件升级至 v{}（保持当前已关闭状态）。",
                    manifest.name, manifest.version
                )
            };
            ok(msg, payload)
        }
        Err(err) => failed(format!("{err:#}"), build_catalog_payload()),
    }
}

/// 检查单个已安装插件的远程更新状态：
/// - 官方插件发现兼容新版时直接下载、冒烟自检并完成升级（保留上一版回退槽）；
/// - 第三方目录源插件发现新版时刷新目录暴露 `update_available`，交由前端触发第三方信任确认弹窗；
/// - 已是最新版或受限于当前 Swivox 版本时给出明确状态提示。
pub async fn check_and_update_single_plugin(
    plugin_id: String,
) -> CommandResult<PluginCatalogPayload> {
    let trimmed = plugin_id.trim().to_string();
    let remote_err = refresh_remote_plugin_catalog(true).await.err();
    let catalog = inspect_plugin_catalog();
    let Some(item) = catalog.iter().find(|p| p.id == trimmed).cloned() else {
        return failed(
            format!("未找到插件 `{trimmed}`。"),
            build_catalog_payload(),
        );
    };

    if let Some(ref new_ver) = item.update_available {
        if item.official {
            let prev_ver = item.version.clone();
            let res = install_catalog_provider_plugin(trimmed).await;
            if res.status == "ok" {
                return ok(
                    format!(
                        "已将「{}」从 v{} 更新至最新版本 v{}。",
                        item.name, prev_ver, new_ver
                    ),
                    res.payload,
                );
            }
            return res;
        }
        return ok(
            format!(
                "检测到第三方插件「{}」有新版本 v{}，请点击「更新至 v{}」确认信任后完成升级。",
                item.name, new_ver, new_ver
            ),
            build_catalog_payload(),
        );
    }

    if let Some(ref blocked_ver) = item.blocked_latest_version {
        return ok(
            format!(
                "检测到「{}」有新版 v{}，需先升级 Swivox 后再更新（当前运行 v{} 已是兼容最新版）。",
                item.name, blocked_ver, item.version
            ),
            build_catalog_payload(),
        );
    }

    if let Some(err) = remote_err {
        return failed(
            format!("检查「{}」更新失败：{err}", item.name),
            build_catalog_payload(),
        );
    }

    ok(
        format!("「{}」(v{}) 当前已是最新版本。", item.name, item.version),
        build_catalog_payload(),
    )
}

/// 一键批量更新所有当前宿主兼容且存在新版本的已安装官方插件（第三方插件保留独立信任确认，不静默批量升级）。
pub async fn update_all_compatible_official_plugins() -> CommandResult<PluginCatalogPayload> {
    let candidates: Vec<(String, String)> = inspect_plugin_catalog()
        .into_iter()
        .filter(|p| p.state.is_installed() && p.official && p.update_available.is_some())
        .map(|p| (p.id, p.name))
        .collect();

    if candidates.is_empty() {
        return ok(
            "所有已安装官方插件均已是当前最新版本。",
            build_catalog_payload(),
        );
    }

    let mut updated_labels = Vec::new();
    let mut errors = Vec::new();

    for (pid, pname) in candidates {
        match install_plugin_from_catalog(&pid, Some("official")).await {
            Ok(manifest) => {
                if is_plugin_enabled(&manifest.id) {
                    sync_single_plugin_caches(&manifest.id).await;
                    if manifest.id == "codex" {
                        crate::auto_takeover::apply_enabled(crate::auto_takeover::is_enabled());
                    }
                }
                updated_labels.push(format!("{} v{}", manifest.name, manifest.version));
            }
            Err(err) => {
                errors.push(format!("{pname}: {err:#}"));
            }
        }
    }

    let payload = build_catalog_payload();
    if errors.is_empty() {
        ok(
            format!(
                "已一键更新 {} 个官方插件：{}。",
                updated_labels.len(),
                updated_labels.join("、")
            ),
            payload,
        )
    } else {
        failed(
            format!(
                "批量更新完成（成功 {} 个，失败 {} 个）：{}",
                updated_labels.len(),
                errors.len(),
                errors.join("；")
            ),
            payload,
        )
    }
}

/// 手动将指定已安装插件回退至本地 `rollback/<id>/` 保存的上一可用版本。
pub async fn rollback_provider_plugin(
    plugin_id: String,
) -> CommandResult<PluginCatalogPayload> {
    let trimmed = plugin_id.trim().to_string();
    match rollback_installed_plugin(&trimmed).await {
        Ok(manifest) => {
            if is_plugin_enabled(&manifest.id) {
                sync_single_plugin_caches(&manifest.id).await;
                if manifest.id == "codex" {
                    crate::auto_takeover::apply_enabled(crate::auto_takeover::is_enabled());
                }
            }
            let payload = build_catalog_payload();
            ok(
                format!(
                    "已将「{}」插件回退至上一版本 v{}。",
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn crc32_bytes(data: &[u8]) -> u32 {
        let mut c: u32 = 0xffff_ffff;
        for &b in data {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if (c & 1) != 0 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
        }
        !c
    }

    fn build_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for &(name, data) in entries {
            let offset = out.len() as u32;
            let crc = crc32_bytes(data);
            let len = data.len() as u32;
            let name_b = name.as_bytes();
            let nlen = name_b.len() as u16;

            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes());
            out.extend_from_slice(&0x0800u16.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // stored
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(&0x5821u16.to_le_bytes());
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&nlen.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(name_b);
            out.extend_from_slice(data);

            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&((3u16 << 8) | 20).to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&0x0800u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0x5821u16.to_le_bytes());
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&nlen.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&((0o100755u32) << 16).to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name_b);
        }
        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        let count = entries.len() as u16;
        out.extend_from_slice(&central);
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn build_mock_plugin_zip(id: &str, ver: &str, min_host: &str) -> Vec<u8> {
        let manifest = format!(
            r#"{{
                "apiVersion": 1,
                "id": "{id}",
                "name": "Plugin {id}",
                "vendor": "Swivox",
                "version": "{ver}",
                "minHostVersion": "{min_host}",
                "entrypoint": {{ "any": "bin/worker.sh" }},
                "supportedPlatforms": ["macOS", "Linux"],
                "uiMode": "standard"
            }}"#
        );
        let script = r#"#!/bin/sh
while IFS= read -r line; do
  req_id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -z "$req_id" ] && req_id=1
  case "$line" in
    *'"plugin.ping"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"pong":true,"apiVersion":1}}\n' "$req_id"
      ;;
    *'"lifecycle.shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"shutdown":true}}\n' "$req_id"
      exit 0
      ;;
    *'"host.detect"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"found":true,"running":false}}\n' "$req_id"
      ;;
    *'"host.runtime_summary"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"accountOrProfileCount":0,"homeDir":"/tmp","running":false}}\n' "$req_id"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"result":null}\n' "$req_id"
      ;;
  esac
done
"#;
        build_stored_zip(&[
            ("plugin.json", manifest.as_bytes()),
            ("bin/worker.sh", script.as_bytes()),
        ])
    }

    struct ScopedEnv {
        prev_state: Option<std::ffi::OsString>,
        prev_idx: Option<std::ffi::OsString>,
        prev_settings: Option<PathBuf>,
    }

    impl ScopedEnv {
        fn enter(state_dir: &Path, idx_path: &Path) -> Self {
            let prev_state = std::env::var_os("SWIVOX_STATE_DIR");
            let prev_idx = std::env::var_os("SWIVOX_PLUGIN_INDEX_URL");
            unsafe {
                std::env::set_var("SWIVOX_STATE_DIR", state_dir);
                std::env::set_var("SWIVOX_PLUGIN_INDEX_URL", idx_path);
            }
            let prev_settings = swivox_core::paths::set_settings_path_for_tests(Some(
                state_dir.join("settings.json"),
            ));
            Self {
                prev_state,
                prev_idx,
                prev_settings,
            }
        }
    }

    impl Drop for ScopedEnv {
        fn drop(&mut self) {
            swivox_core::paths::set_settings_path_for_tests(self.prev_settings.take());
            unsafe {
                match &self.prev_state {
                    Some(v) => std::env::set_var("SWIVOX_STATE_DIR", v),
                    None => std::env::remove_var("SWIVOX_STATE_DIR"),
                }
                match &self.prev_idx {
                    Some(v) => std::env::set_var("SWIVOX_PLUGIN_INDEX_URL", v),
                    None => std::env::remove_var("SWIVOX_PLUGIN_INDEX_URL"),
                }
            }
        }
    }

    #[test]
    fn update_all_compatible_official_plugins_skips_third_party_and_incompatible_entries_and_rollback_restores() {
        let _lock = crate::commands::lock_global_state_for_test();
        let temp = tempfile::tempdir().unwrap();
        let feed_dir = temp.path().join("feed");
        std::fs::create_dir_all(&feed_dir).unwrap();

        let gem_030 = build_mock_plugin_zip("gemini", "0.3.0", "0.2.0");
        let gem_031 = build_mock_plugin_zip("gemini", "0.3.1", "0.2.0");
        let agy_030 = build_mock_plugin_zip("antigravity", "0.3.0", "0.2.0");
        let agy_040_incompat = build_mock_plugin_zip("antigravity", "0.4.0", "99.0.0");
        let tp_010 = build_mock_plugin_zip("community-tp", "0.1.0", "0.2.0");
        let tp_020 = build_mock_plugin_zip("community-tp", "0.2.0", "0.2.0");

        std::fs::write(feed_dir.join("gemini-031.zip"), &gem_031).unwrap();
        std::fs::write(feed_dir.join("agy-040.zip"), &agy_040_incompat).unwrap();
        std::fs::write(feed_dir.join("tp-020.zip"), &tp_020).unwrap();

        let official_idx = feed_dir.join("official-index.json");
        std::fs::write(
            &official_idx,
            r#"{
                "schemaVersion": 1,
                "repository": "aurorax-neo/swivox",
                "plugins": [
                    {
                        "id": "gemini",
                        "name": "Gemini",
                        "vendor": "Google",
                        "version": "0.3.1",
                        "official": true,
                        "minHostVersion": "0.2.0",
                        "packages": { "any": { "url": "gemini-031.zip" } }
                    },
                    {
                        "id": "antigravity",
                        "name": "Antigravity",
                        "vendor": "Google DeepMind",
                        "version": "0.4.0",
                        "official": true,
                        "minHostVersion": "99.0.0",
                        "packages": { "any": { "url": "agy-040.zip" } }
                    }
                ]
            }"#,
        )
        .unwrap();

        let tp_idx = feed_dir.join("tp-index.json");
        std::fs::write(
            &tp_idx,
            r#"{
                "schemaVersion": 1,
                "plugins": [
                    {
                        "id": "community-tp",
                        "name": "Community TP",
                        "vendor": "3P",
                        "version": "0.2.0",
                        "minHostVersion": "0.2.0",
                        "packages": { "any": { "url": "tp-020.zip" } }
                    }
                ]
            }"#,
        )
        .unwrap();

        let _env = ScopedEnv::enter(temp.path(), &official_idx);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async move {
            swivox_core::plugin_installer::install_plugin_from_zip_bytes(&gem_030, None, "official")
                .unwrap();
            swivox_core::plugin_installer::install_plugin_from_zip_bytes(&agy_030, None, "official")
                .unwrap();
            swivox_core::plugin_installer::install_plugin_from_zip_bytes(
                &tp_010,
                None,
                "source:Community",
            )
            .unwrap();
            upsert_plugin_source("Community", &tp_idx.display().to_string()).unwrap();
            refresh_remote_plugin_catalog(true).await.unwrap();

            // Batch official update: updates gemini (0.3.0 -> 0.3.1), skips antigravity (RequiresHostUpgrade 99.0.0), skips 3p community-tp!
            let batch_res = update_all_compatible_official_plugins().await;
            assert_eq!(batch_res.status, "ok", "batch msg: {}", batch_res.message);

            let gem_after = batch_res
                .payload
                .plugins
                .iter()
                .find(|p| p.id == "gemini")
                .unwrap();
            assert_eq!(gem_after.version, "0.3.1");
            assert_eq!(gem_after.rollback_version.as_deref(), Some("0.3.0"));

            let agy_after = batch_res
                .payload
                .plugins
                .iter()
                .find(|p| p.id == "antigravity")
                .unwrap();
            assert_eq!(agy_after.version, "0.3.0");

            let tp_after = batch_res
                .payload
                .plugins
                .iter()
                .find(|p| p.id == "community-tp")
                .unwrap();
            assert_eq!(
                tp_after.version, "0.1.0",
                "3rd-party plugin must not be silently batch-updated without trust dialog"
            );

            // Rollback command restores gemini back to 0.3.0 and clears rollback_version
            let rb_res = rollback_provider_plugin("gemini".to_string()).await;
            assert_eq!(rb_res.status, "ok", "rb msg: {}", rb_res.message);
            let gem_rb = rb_res
                .payload
                .plugins
                .iter()
                .find(|p| p.id == "gemini")
                .unwrap();
            assert_eq!(gem_rb.version, "0.3.0");
            assert_eq!(gem_rb.rollback_version, None);

            swivox_core::plugin_runner::stop_all_plugin_workers().await;
        });
    }

    #[test]
    fn check_and_update_single_plugin_upgrades_official_reports_latest_and_preserves_3p_trust_gate() {
        let _lock = crate::commands::lock_global_state_for_test();
        let temp = tempfile::tempdir().unwrap();
        let feed_dir = temp.path().join("feed-single");
        std::fs::create_dir_all(&feed_dir).unwrap();

        let gem_030 = build_mock_plugin_zip("gemini", "0.3.0", "0.2.0");
        let gem_031 = build_mock_plugin_zip("gemini", "0.3.1", "0.2.0");
        let tp_010 = build_mock_plugin_zip("community-tp", "0.1.0", "0.2.0");
        let tp_020 = build_mock_plugin_zip("community-tp", "0.2.0", "0.2.0");

        std::fs::write(feed_dir.join("gemini-031.zip"), &gem_031).unwrap();
        std::fs::write(feed_dir.join("tp-020.zip"), &tp_020).unwrap();

        let official_idx = feed_dir.join("official-index.json");
        std::fs::write(
            &official_idx,
            r#"{
                "schemaVersion": 1,
                "repository": "aurorax-neo/swivox",
                "plugins": [
                    {
                        "id": "gemini",
                        "name": "Gemini",
                        "vendor": "Google",
                        "version": "0.3.1",
                        "official": true,
                        "minHostVersion": "0.2.0",
                        "packages": { "any": { "url": "gemini-031.zip" } }
                    }
                ]
            }"#,
        )
        .unwrap();

        let tp_idx = feed_dir.join("tp-index.json");
        std::fs::write(
            &tp_idx,
            r#"{
                "schemaVersion": 1,
                "plugins": [
                    {
                        "id": "community-tp",
                        "name": "Community TP",
                        "vendor": "3P",
                        "version": "0.2.0",
                        "minHostVersion": "0.2.0",
                        "packages": { "any": { "url": "tp-020.zip" } }
                    }
                ]
            }"#,
        )
        .unwrap();

        let _env = ScopedEnv::enter(temp.path(), &official_idx);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async move {
            swivox_core::plugin_installer::install_plugin_from_zip_bytes(&gem_030, None, "official")
                .unwrap();
            swivox_core::plugin_installer::install_plugin_from_zip_bytes(
                &tp_010,
                None,
                "source:Community",
            )
            .unwrap();
            upsert_plugin_source("Community", &tp_idx.display().to_string()).unwrap();

            // 1. Official plugin with newer remote version auto-upgrades 0.3.0 -> 0.3.1
            let up_res = check_and_update_single_plugin("gemini".to_string()).await;
            assert_eq!(up_res.status, "ok", "msg: {}", up_res.message);
            let gem = up_res
                .payload
                .plugins
                .iter()
                .find(|p| p.id == "gemini")
                .unwrap();
            assert_eq!(gem.version, "0.3.1");
            assert_eq!(gem.rollback_version.as_deref(), Some("0.3.0"));

            // 2. Checking again when already at 0.3.1 reports already up to date
            let latest_res = check_and_update_single_plugin("gemini".to_string()).await;
            assert_eq!(latest_res.status, "ok");
            assert!(
                latest_res.message.contains("已是最新版本"),
                "unexpected latest msg: {}",
                latest_res.message
            );

            // 3. Third-party plugin refreshes catalog and exposes update_available = 0.2.0 without silent install
            let tp_res = check_and_update_single_plugin("community-tp".to_string()).await;
            assert_eq!(tp_res.status, "ok");
            let tp = tp_res
                .payload
                .plugins
                .iter()
                .find(|p| p.id == "community-tp")
                .unwrap();
            assert_eq!(tp.version, "0.1.0");
            assert_eq!(tp.update_available.as_deref(), Some("0.2.0"));

            swivox_core::plugin_runner::stop_all_plugin_workers().await;
        });
    }

    #[test]
    fn refresh_provider_plugins_catalog_auto_fetches_remote_index_when_cache_is_missing() {
        let _lock = crate::commands::lock_global_state_for_test();
        let temp = tempfile::tempdir().unwrap();
        let feed_dir = temp.path().join("feed-cold");
        std::fs::create_dir_all(&feed_dir).unwrap();

        let gem_zip = build_mock_plugin_zip("gemini", "0.3.11", "0.3.0");
        std::fs::write(feed_dir.join("gemini-0.3.11.zip"), &gem_zip).unwrap();

        let official_idx = feed_dir.join("official-index.json");
        std::fs::write(
            &official_idx,
            r#"{
                "schemaVersion": 1,
                "repository": "aurorax-neo/swivox",
                "plugins": [
                    {
                        "id": "gemini",
                        "name": "Gemini",
                        "vendor": "Google",
                        "version": "0.3.11",
                        "official": true,
                        "minHostVersion": "0.3.0",
                        "supportedPlatforms": ["macOS", "Windows", "Linux"],
                        "packages": { "any": { "url": "gemini-0.3.11.zip" } }
                    }
                ]
            }"#,
        )
        .unwrap();

        let _env = ScopedEnv::enter(temp.path(), &official_idx);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async move {
            // 模拟首次冷启动（无 catalog-cache.json）：即使传入 fetch_remote_index=false，也必须自动拉取线上目录
            let res = refresh_provider_plugins_catalog(false).await;
            assert_eq!(res.status, "ok", "msg: {}", res.message);
            let gem = res
                .payload
                .plugins
                .iter()
                .find(|p| p.id == "gemini")
                .expect("gemini must appear after cold auto-refresh");
            assert_eq!(gem.version, "0.3.11");
            assert!(gem.download_available);
            assert!(temp.path().join("plugins/catalog-cache.json").is_file());
        });
    }
}
