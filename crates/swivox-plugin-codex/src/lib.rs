//! OpenAI Codex / ChatGPT Desktop 独立 `--stdio-rpc` 服务商插件实现。
//!
//! 负责向宿主提供本机 Codex 安装与运行态探测、缓存清理目录、点灯人凭据摘要及 `~/.swivox` 本地数据卸载清理。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::bail;
use async_trait::async_trait;
use serde_json::{Value, json};
use swivox_core::settings::SettingsStore;
use swivox_plugin_api::{
    HostClientDetection, LaunchTargetStatus, PluginCacheRootSpec, PluginDescriptor,
    PluginLamplighterAccount, PluginRuntimeContext, PluginRuntimeSummary, ProviderPlugin,
    StdioPluginHandler,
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
                let lower = p.exe_file.to_ascii_lowercase();
                lower == "codex.exe" || lower == "chatgpt.exe"
            })
    }
}

fn collect_codex_cache_roots() -> Vec<PluginCacheRootSpec> {
    let codex_home = swivox_core::codex_home::default_codex_home_dir();
    #[allow(unused_mut)]
    let mut roots = vec![PluginCacheRootSpec {
        id: "codex-home-cache".to_string(),
        title: "Codex".to_string(),
        path: codex_home.join("cache"),
        cleanable: true,
        note: "CODEX_HOME 本地缓存目录（保留 auth.json、config.toml、sessions 与 skills）".to_string(),
    }];
    if let Some(base) = directories::BaseDirs::new() {
        #[cfg(target_os = "macos")]
        {
            roots.push(PluginCacheRootSpec {
                id: "codex-macos-caches".to_string(),
                title: "Codex".to_string(),
                path: base.home_dir().join("Library/Caches/com.openai.codex"),
                cleanable: true,
                note: "macOS Codex 客户端系统缓存目录".to_string(),
            });
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = base;
        }
    }
    roots
}

fn collect_codex_lamplighter_accounts() -> Vec<PluginLamplighterAccount> {
    let official_state = swivox_core::official_accounts::load_official_accounts_state();
    let mut out = Vec::new();
    for acc in &official_state.accounts {
        if acc.tokens.access_token.trim().is_empty()
            && acc
                .tokens
                .refresh_token
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
        {
            continue;
        }
        let proxy_spec = swivox_core::official_accounts::effective_proxy_for_account(Some(acc));
        out.push(PluginLamplighterAccount {
            client_id: "codex".to_string(),
            account_key: format!("swivox_codex:{}", acc.id),
            provider: "codex".to_string(),
            email: acc.email.clone(),
            note_name: acc.label.clone().or_else(|| acc.account_name.clone()),
            source_kind: "swivox_codex".to_string(),
            raw_account_id: acc.id.clone(),
            access_token: acc.tokens.access_token.clone(),
            refresh_token: acc.tokens.refresh_token.clone(),
            chatgpt_account_id: acc.account_id.clone(),
            google_project_id: None,
            proxy_spec,
            cached_plan: acc
                .plan_type
                .clone()
                .or_else(|| acc.quota.as_ref().and_then(|q| q.plan_type.clone())),
        });
    }
    out
}

fn purge_codex_local_data(swivox_dir_hint: Option<&Path>) {
    let oa_path = swivox_core::paths::default_official_accounts_path();
    if oa_path.is_file() {
        let _ = std::fs::remove_file(&oa_path);
    }
    if let Some(dir) = swivox_dir_hint.filter(|p| !p.as_os_str().is_empty()) {
        let hinted = dir.join("official-accounts.json");
        if hinted.is_file() {
            let _ = std::fs::remove_file(&hinted);
        }
    }
    let store = SettingsStore::default();
    if let Ok(mut settings) = store.load() {
        settings.relay_profiles.clear();
        settings.active_relay_id.clear();
        let _ = store.save(&settings);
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
        let custom_path_value = settings.codex_app_path.trim().to_string();
        let configured = Some(custom_path_value.as_str())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.exists());
        let detected = configured.or_else(swivox_core::app_paths::find_latest_codex_app_dir_default);
        let running = is_codex_process_running();
        let (found, version, path_str) = match detected {
            Some(path) => (
                true,
                read_macos_plist_version(&path),
                Some(path.display().to_string()),
            ),
            None => (false, None, None),
        };
        let target = LaunchTargetStatus {
            key: "codex".to_string(),
            label_zh: "Codex".to_string(),
            label_en: "Codex".to_string(),
            found,
            running,
            path: path_str.clone(),
            version: version.clone(),
            pid: None,
            extra_badge: None,
            custom_path_value,
        };
        HostClientDetection {
            found,
            running,
            version,
            path: path_str,
            extra_badge: None,
            targets: vec![target],
            health_cards: Vec::new(),
            launch_conflict: false,
            launch_conflict_note_zh: None,
            launch_conflict_note_en: None,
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
        purge_codex_local_data(None);
        Ok(())
    }

    fn collect_lamplighter_accounts(&self) -> Vec<PluginLamplighterAccount> {
        collect_codex_lamplighter_accounts()
    }

    fn cache_roots(&self) -> Vec<PluginCacheRootSpec> {
        collect_codex_cache_roots()
    }
}

pub struct CodexStdioRpcHandler;

#[async_trait]
impl StdioPluginHandler for CodexStdioRpcHandler {
    async fn handle(
        &self,
        method: &str,
        _params: Value,
        ctx: &PluginRuntimeContext,
    ) -> anyhow::Result<Value> {
        let provider = CodexProviderPlugin;
        match method {
            "host.detect" => Ok(serde_json::to_value(provider.detect_host_installation())?),
            "host.runtime_summary" => Ok(serde_json::to_value(provider.runtime_summary())?),
            "host.cache_roots" => Ok(serde_json::to_value(provider.cache_roots())?),
            "lamplighter.accounts" => {
                Ok(serde_json::to_value(provider.collect_lamplighter_accounts())?)
            }
            "lifecycle.purge_data" => {
                purge_codex_local_data(Some(&ctx.swivox_dir));
                Ok(json!({ "purged": true }))
            }
            other => bail!("Codex 插件不支持的 RPC 方法: {other}"),
        }
    }
}
