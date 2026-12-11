//! Google Antigravity（Desktop + IDE）服务商插件实现。
//!
//! 负责向宿主提供插件元信息、本机 Antigravity 桌面版与 IDE 探测、生命周期守护钩子及 `~/.swivox` 本地数据卸载清理。

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use swivox_core::antigravity::{
    AntigravityClientKind, desktop_user_data_dir, discover_installation,
    ensure_background_enhance_supervisor, load_antigravity_state,
};
use swivox_plugin_api::{
    HostClientDetection, PluginDescriptor, PluginRuntimeSummary, ProviderPlugin,
};

pub struct AntigravityProviderPlugin;

impl AntigravityProviderPlugin {
    pub fn arc() -> Arc<dyn ProviderPlugin> {
        Arc::new(Self)
    }
}

#[async_trait]
impl ProviderPlugin for AntigravityProviderPlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "antigravity",
            name: "Antigravity",
            vendor: "Google DeepMind",
            version: env!("CARGO_PKG_VERSION"),
            summary_zh: "Google Antigravity 桌面版与 IDE 多账号 OAuth、三端点 5h/7d 配额、state.vscdb + Keyring 热切号、设备指纹隔离与免 TUN 代理启动。",
            summary_en: "Google Antigravity Desktop & IDE multi-account OAuth, 5h/7d quota, state.vscdb + Keyring hot switch, device fingerprint isolation & proxy launch.",
            capabilities_zh: &[
                "Google OAuth PKCE 多账号",
                "三端点 5h/7d 实时配额",
                "state.vscdb + Keyring 热切号",
                "每号独立设备指纹隔离",
                "桌面版 / IDE 免 TUN 代理启动",
                "5h 分组自动点火",
            ],
            capabilities_en: &[
                "Google OAuth PKCE Accounts",
                "5h/7d Cloud Code Quota",
                "state.vscdb + Keyring Switch",
                "Device Fingerprint Isolation",
                "Proxy-Free Isolated Launch",
                "5h Group Auto-Ignition",
            ],
            supported_platforms: &["macOS", "Windows", "Linux"],
            proxy_slots: &[
                "antigravity_oauth",
                "antigravity_desktop",
                "antigravity_ide",
                "antigravity_ignition",
            ],
            lamplighter_client_id: Some("antigravity"),
        }
    }

    fn detect_host_installation(&self) -> HostClientDetection {
        let state = load_antigravity_state();
        let desktop = discover_installation(
            AntigravityClientKind::Desktop,
            Some(&state.custom_desktop_path),
            state.cdp_port,
        );
        let ide = discover_installation(
            AntigravityClientKind::Ide,
            Some(&state.custom_ide_path),
            state.cdp_port,
        );

        let found = desktop.found || ide.found;
        let running = desktop.running || ide.running;
        let version = desktop.version.clone().or_else(|| ide.version.clone());
        let path = desktop
            .app_or_exe_path
            .clone()
            .or_else(|| ide.app_or_exe_path.clone());
        let extra_badge = match (desktop.found, ide.found) {
            (true, true) => Some("Desktop + IDE".to_string()),
            (true, false) => Some("Desktop".to_string()),
            (false, true) => Some("IDE".to_string()),
            (false, false) => None,
        };

        HostClientDetection {
            found,
            running,
            version,
            path,
            extra_badge,
        }
    }

    fn runtime_summary(&self) -> PluginRuntimeSummary {
        let state = load_antigravity_state();
        let desktop = discover_installation(
            AntigravityClientKind::Desktop,
            Some(&state.custom_desktop_path),
            state.cdp_port,
        );
        let ide = discover_installation(
            AntigravityClientKind::Ide,
            Some(&state.custom_ide_path),
            state.cdp_port,
        );
        let active_label = state
            .active_account_id
            .as_deref()
            .and_then(|act| state.accounts.iter().find(|a| a.id == act))
            .map(|acc| {
                acc.label
                    .clone()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| acc.email.clone())
            });

        PluginRuntimeSummary {
            account_or_profile_count: state.accounts.len(),
            active_label,
            home_dir: desktop_user_data_dir().display().to_string(),
            running: desktop.running || ide.running,
        }
    }

    fn on_enable(&self, tokio_handle: Option<&tokio::runtime::Handle>) -> anyhow::Result<()> {
        if let Some(handle) = tokio_handle {
            ensure_background_enhance_supervisor(handle.clone());
        }
        Ok(())
    }

    fn on_uninstall(&self, _plugin_workspace: &Path, purge_user_data: bool) -> anyhow::Result<()> {
        if !purge_user_data {
            return Ok(());
        }
        // 仅清理 Swivox 本地 Antigravity 账号与 OAuth 缓存，永久保留本机原始设备指纹基线，且不触碰官方应用数据目录
        let state_path = swivox_core::paths::default_antigravity_state_path();
        if state_path.is_file() {
            let _ = std::fs::remove_file(&state_path);
        }
        let oauth_cache = swivox_core::paths::default_antigravity_oauth_clients_cache_path();
        if oauth_cache.is_file() {
            let _ = std::fs::remove_file(&oauth_cache);
        }
        Ok(())
    }
}
