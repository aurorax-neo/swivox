//! OpenAI Codex / ChatGPT Desktop 服务商插件实现。
//!
//! 负责向宿主提供插件元信息、本机 Codex 安装与运行态探测、生命周期钩子及 `~/.swivox` 本地数据卸载清理。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use swivox_core::settings::SettingsStore;
use swivox_plugin_api::{
    HostClientDetection, PluginDescriptor, PluginRuntimeSummary, ProviderPlugin,
};

pub struct CodexProviderPlugin;

impl CodexProviderPlugin {
    pub fn arc() -> Arc<dyn ProviderPlugin> {
        Arc::new(Self)
    }
}

fn read_macos_plist_version(app_or_dir: &Path) -> Option<String> {
    let mut cur = Some(app_or_dir);
    while let Some(p) = cur {
        if p.extension().is_some_and(|e| e == "app") {
            let plist = p.join("Contents/Info.plist");
            if let Ok(raw) = std::fs::read_to_string(&plist) {
                return extract_plist_string_key(&raw, "CFBundleShortVersionString")
                    .or_else(|| extract_plist_string_key(&raw, "CFBundleVersion"));
            }
        }
        cur = p.parent();
    }
    None
}

fn extract_plist_string_key(raw: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let idx = raw.find(&needle)?;
    let rest = &raw[idx + needle.len()..];
    let s_start = rest.find("<string>")?;
    let after_start = &rest[s_start + "<string>".len()..];
    let s_end = after_start.find("</string>")?;
    let val = after_start[..s_end].trim();
    (!val.is_empty()).then(|| val.to_string())
}

fn is_codex_process_running() -> bool {
    #[cfg(unix)]
    {
        let Ok(out) = std::process::Command::new("ps")
            .args(["-axo", "comm="])
            .output()
        else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines().any(|line| {
            let trimmed = line.trim();
            trimmed.ends_with("/Codex")
                || trimmed == "Codex"
                || trimmed.ends_with("/Codex.app/Contents/MacOS/Codex")
        })
    }
    #[cfg(windows)]
    {
        swivox_core::windows_enumerate_processes()
            .into_iter()
            .any(|p| {
                let lower = p.name.to_ascii_lowercase();
                lower == "codex.exe" || lower == "chatgpt.exe"
            })
    }
}

#[async_trait]
impl ProviderPlugin for CodexProviderPlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "codex",
            name: "Codex",
            vendor: "OpenAI",
            version: env!("CARGO_PKG_VERSION"),
            summary_zh: "OpenAI Codex / ChatGPT Desktop 多官方账号与配额、第三方 API 供应商切换、每模型上下文窗口、多开、会话、MCP 与 Skills 管理。",
            summary_en: "OpenAI Codex / ChatGPT Desktop multi-account & quota, API relay profiles, per-model context limits, multi-instance, sessions, MCP & Skills.",
            capabilities_zh: &[
                "多官方账号 OAuth & 配额",
                "第三方 API 供应商切换",
                "每模型窗口 & 自动压缩",
                "协议代理 & 自动接管",
                "MCP / Skills / 本地会话",
                "5h 窗口自动点火",
            ],
            capabilities_en: &[
                "Multi-Account OAuth & Quota",
                "3rd-Party API Relay",
                "Per-Model Context Limits",
                "Protocol Proxy & Takeover",
                "MCP / Skills / Sessions",
                "5h Auto-Ignition",
            ],
            supported_platforms: &["macOS", "Windows", "Linux"],
            proxy_slots: &["codex_official", "codex_ignition"],
            lamplighter_client_id: Some("codex"),
        }
    }

    fn detect_host_installation(&self) -> HostClientDetection {
        let settings = SettingsStore::default().load().unwrap_or_default();
        let configured = Some(settings.codex_app_path.trim())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.exists());
        let detected = configured.or_else(swivox_core::app_paths::find_latest_codex_app_dir_default);
        let running = is_codex_process_running();
        match detected {
            Some(path) => HostClientDetection {
                found: true,
                running,
                version: read_macos_plist_version(&path),
                path: Some(path.display().to_string()),
                extra_badge: None,
            },
            None => HostClientDetection {
                found: false,
                running,
                version: None,
                path: None,
                extra_badge: None,
            },
        }
    }

    fn runtime_summary(&self) -> PluginRuntimeSummary {
        let settings = SettingsStore::default().load().unwrap_or_default();
        let official_state = swivox_core::official_accounts::load_official_accounts_state();
        let count = official_state.accounts.len() + settings.relay_profiles.len();

        let active_relay = (!settings.active_relay_id.trim().is_empty())
            .then(|| {
                settings
                    .relay_profiles
                    .iter()
                    .find(|p| p.id == settings.active_relay_id)
                    .map(|p| p.name.clone())
            })
            .flatten();
        let active_label = active_relay.or_else(|| {
            official_state
                .active_account_id
                .as_deref()
                .and_then(|act| official_state.accounts.iter().find(|a| a.id == act))
                .map(|acc| {
                    acc.label
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| acc.email.clone())
                })
        });

        PluginRuntimeSummary {
            account_or_profile_count: count,
            active_label,
            home_dir: swivox_core::codex_home::default_codex_home_dir()
                .display()
                .to_string(),
            running: is_codex_process_running(),
        }
    }

    fn on_uninstall(&self, _plugin_workspace: &Path, purge_user_data: bool) -> anyhow::Result<()> {
        if !purge_user_data {
            return Ok(());
        }
        // 仅清理 Swivox 自身在 ~/.swivox 下的 Codex 账号与供应商配置，绝不触碰用户真实的 ~/.codex 目录
        let oa_path = swivox_core::paths::default_official_accounts_path();
        if oa_path.is_file() {
            let _ = std::fs::remove_file(&oa_path);
        }
        let store = SettingsStore::default();
        if let Ok(mut settings) = store.load() {
            settings.relay_profiles.clear();
            settings.active_relay_id.clear();
            let _ = store.save(&settings);
        }
        Ok(())
    }
}
