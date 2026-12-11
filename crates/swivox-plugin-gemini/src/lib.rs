//! Google `/Applications/Gemini.app`（`com.google.GeminiMacOS`）服务商插件实现。
//!
//! 能力矩阵：
//! - 多 Google 账号 OAuth PKCE (`S256`) 登录、重新授权（需二次确认）、弹窗编辑、多选导出（文件 `0600` / 剪贴板）
//! - Google Cloud Code 5h / 7d 实时配额与点灯人（Lamplighter）`gemini` 隔离客户端监控及 5h 自动点火
//! - `/Applications/Gemini.app` 免 TUN 隔离代理启动 / 停止 / 重启（`HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `GRPC_ADDRESS_HTTP_PROXY`）
//! - 内置 Code Mode（`Contents/Helpers/agy`）共享 `~/.gemini/` 凭据同步（`oauth_creds.json`、`google_accounts.json`、`jetski-standalone-oauth-token`）
//! - `~/.gemini/config/mcp_config.json` 可视化 CRUD 与 5 个内置官方 `Contents/Helpers/*_mcp_server` 一键挂载
//! - `~/.gemini/config/skills/` 技能仓库安装、启停软链与备份恢复

pub mod accounts;
pub mod mcp;
pub mod process;
pub mod skills;

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use swivox_core::antigravity::AntigravityQuotaSnapshot;
use swivox_plugin_api::{
    HostClientDetection, PluginCacheRootSpec, PluginDescriptor, PluginLamplighterAccount,
    PluginRuntimeSummary, ProviderPlugin,
};

use crate::accounts::{
    effective_dot_gemini_dir, effective_gemini_accounts_path, effective_proxy_for_gemini_account,
    ensure_fresh_gemini_account_token, load_gemini_state, update_cached_quota_from_lamplighter,
};
use crate::process::discover_gemini_installation;

pub struct GeminiProviderPlugin;

impl GeminiProviderPlugin {
    pub fn arc() -> Arc<dyn ProviderPlugin> {
        Arc::new(Self)
    }
}

#[async_trait]
impl ProviderPlugin for GeminiProviderPlugin {
    fn descriptor(&self) -> PluginDescriptor {
        PluginDescriptor {
            id: "gemini",
            name: "Gemini",
            vendor: "Google",
            version: env!("CARGO_PKG_VERSION"),
            summary_zh: "Google /Applications/Gemini.app 原生客户端与内置 Code Mode (Helpers/agy) 多账号 OAuth、5h/7d 配额与自动点火、免 TUN 代理启动、内置 MCP Server 与 Skills 管理。",
            summary_en: "Google /Applications/Gemini.app & bundled Code Mode (Helpers/agy) multi-account OAuth, 5h/7d quota & auto-ignition, proxy-free launch, bundled MCP servers & Skills.",
            capabilities_zh: &[
                "Google OAuth PKCE 多账号",
                "5h / 7d 配额 & 自动点火",
                "Gemini.app 免 TUN 代理启动",
                "Code Mode (Helpers/agy) 凭据同步",
                "5 个内置官方 MCP 一键挂载",
                "~/.gemini/config/skills 管理",
            ],
            capabilities_en: &[
                "Google OAuth PKCE Accounts",
                "5h / 7d Quota & Auto-Ignition",
                "Proxy-Free Isolated Launch",
                "Code Mode (Helpers/agy) Sync",
                "5 Bundled Official MCP Servers",
                "~/.gemini/config/skills Manager",
            ],
            supported_platforms: &["macOS"],
            proxy_slots: &["gemini_app", "gemini_ignition"],
            lamplighter_client_id: Some("gemini"),
        }
    }

    fn detect_host_installation(&self) -> HostClientDetection {
        let state = load_gemini_state();
        let install = discover_gemini_installation(Some(&state.custom_app_path));
        let extra_badge = if install.code_mode_agy_running {
            Some("Code Mode (agy) 运行中".to_string())
        } else if install.agy_helper_path.is_some() {
            Some(format!(
                "Code Mode + {} MCP",
                install.bundled_mcp_helpers.len()
            ))
        } else {
            None
        };

        HostClientDetection {
            found: install.found,
            running: install.running,
            version: install.version,
            path: install.bundle_path,
            extra_badge,
        }
    }

    fn runtime_summary(&self) -> PluginRuntimeSummary {
        let state = load_gemini_state();
        let install = discover_gemini_installation(Some(&state.custom_app_path));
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
            home_dir: effective_dot_gemini_dir().display().to_string(),
            running: install.running || install.code_mode_agy_running,
        }
    }

    fn on_uninstall(&self, plugin_workspace: &Path, purge_user_data: bool) -> anyhow::Result<()> {
        if !purge_user_data {
            return Ok(());
        }
        // 仅清理 Swivox 本地 ~/.swivox/plugins/gemini/ 下的账号与技能状态文件，
        // 绝不触碰用户真实的 ~/.gemini/ 与 /Applications/Gemini.app
        let acc_path = effective_gemini_accounts_path();
        if acc_path.is_file() {
            let _ = std::fs::remove_file(&acc_path);
        }
        let skills_state = plugin_workspace.join("skills-state.json");
        if skills_state.is_file() {
            let _ = std::fs::remove_file(&skills_state);
        }
        Ok(())
    }

    fn collect_lamplighter_accounts(&self) -> Vec<PluginLamplighterAccount> {
        let state = load_gemini_state();
        let mut out = Vec::new();
        for acc in &state.accounts {
            if acc.disabled {
                continue;
            }
            let proxy_spec = effective_proxy_for_gemini_account(Some(acc), &state)
                .ok()
                .flatten();
            out.push(PluginLamplighterAccount {
                client_id: "gemini".to_string(),
                account_key: format!("swivox_gemini:{}", acc.id),
                provider: "gemini".to_string(),
                email: acc.email.clone(),
                note_name: acc.label.clone().or_else(|| acc.name.clone()),
                source_kind: "swivox_gemini",
                raw_account_id: acc.id.clone(),
                access_token: acc.token.access_token.clone(),
                refresh_token: Some(acc.token.refresh_token.clone()),
                chatgpt_account_id: None,
                google_project_id: acc.token.project_id.clone(),
                proxy_spec,
                cached_plan: acc.quota.as_ref().and_then(|q| q.raw_tier_id.clone()),
            });
        }
        out
    }

    async fn refresh_lamplighter_account_token(
        &self,
        raw_account_id: &str,
        force: bool,
        proxy_override: Option<&str>,
    ) -> anyhow::Result<Option<String>> {
        let updated =
            ensure_fresh_gemini_account_token(raw_account_id, force, proxy_override).await?;
        Ok(Some(updated.token.access_token))
    }

    fn cached_lamplighter_quota_json(&self, raw_account_id: &str) -> Option<serde_json::Value> {
        let state = load_gemini_state();
        let quota = state
            .accounts
            .iter()
            .find(|a| a.id == raw_account_id)
            .and_then(|a| a.quota.as_ref())?;
        serde_json::to_value(quota).ok()
    }

    fn sync_lamplighter_quota_json(&self, raw_account_id: &str, quota_json: &serde_json::Value) {
        if let Ok(snap) = serde_json::from_value::<AntigravityQuotaSnapshot>(quota_json.clone()) {
            update_cached_quota_from_lamplighter(raw_account_id, snap);
        }
    }

    fn cache_roots(&self) -> Vec<PluginCacheRootSpec> {
        let Some(base) = directories::BaseDirs::new() else {
            return Vec::new();
        };
        vec![PluginCacheRootSpec {
            id: "gemini-macos-cache".to_string(),
            title: "Gemini".to_string(),
            path: base.home_dir().join("Library/Caches/com.google.GeminiMacOS"),
            cleanable: true,
            note: "Google Gemini macOS 客户端缓存目录（保留 Application Support 与 WebKit 登录态）"
                .to_string(),
        }]
    }
}

#[cfg(test)]
mod tests {
    use swivox_core::antigravity::{AntigravityTokenData, read_dot_gemini_credential_files_in};
    use swivox_core::mcp_config::{McpKeyValue, McpTransport};
    use tempfile::TempDir;

    use crate::accounts::{
        GeminiAccount, GeminiPluginState, export_gemini_accounts_to_file, load_gemini_state,
        save_gemini_state, set_dot_gemini_dir_for_tests, set_gemini_accounts_path_for_tests,
        sync_account_to_dot_gemini_files,
    };
    use crate::mcp::{
        GeminiMcpServerEntry, delete_gemini_mcp_server, import_gemini_mcp_json,
        install_bundled_mcp_preset, load_gemini_mcp_snapshot, set_gemini_mcp_config_path_for_tests,
        set_gemini_mcp_server_enabled, upsert_gemini_mcp_server,
    };
    use crate::process::{GEMINI_MACOS_BUNDLE_ID, inspect_gemini_bundle_at};
    use crate::skills::{load_local_gemini_skills_snapshot, set_gemini_skills_roots_for_tests};

    #[test]
    fn inspects_gemini_app_bundle_with_agy_and_bundled_mcp_helpers() {
        let tmp = TempDir::new().unwrap();
        let app = tmp.path().join("Gemini.app");
        std::fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        std::fs::create_dir_all(app.join("Contents/Helpers")).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.google.GeminiMacOS</string>
<key>CFBundleShortVersionString</key><string>1.153.4.1690</string>
</dict></plist>"#,
        )
        .unwrap();
        std::fs::write(app.join("Contents/MacOS/Gemini"), b"#!/bin/sh\n").unwrap();
        std::fs::write(app.join("Contents/Helpers/agy"), b"#!/bin/sh\n").unwrap();
        std::fs::write(
            app.join("Contents/Helpers/git_mcp_server"),
            b"#!/bin/sh\n",
        )
        .unwrap();
        std::fs::write(
            app.join("Contents/Helpers/apple_apps_mcp_server"),
            b"#!/bin/sh\n",
        )
        .unwrap();

        let info = inspect_gemini_bundle_at(&app).expect("valid Gemini.app bundle");
        assert!(info.found);
        assert_eq!(info.bundle_id.as_deref(), Some(GEMINI_MACOS_BUNDLE_ID));
        assert_eq!(info.version.as_deref(), Some("1.153.4.1690"));
        assert!(info.agy_helper_path.is_some());
        assert_eq!(info.bundled_mcp_helpers.len(), 2);
    }

    #[test]
    fn syncs_dot_gemini_credentials_and_exports_selected_accounts() {
        let tmp = TempDir::new().unwrap();
        let acc_file = tmp.path().join("plugins/gemini/accounts.json");
        let dot_gemini = tmp.path().join(".gemini");

        let prev_acc = set_gemini_accounts_path_for_tests(Some(acc_file));
        let prev_dot = set_dot_gemini_dir_for_tests(Some(dot_gemini.clone()));

        let acc1 = GeminiAccount {
            id: "g-1".to_string(),
            email: "gemini-pro@example.com".to_string(),
            name: Some("Gemini Pro".to_string()),
            label: Some("主力".to_string()),
            token: AntigravityTokenData {
                access_token: "ya29.access_1".to_string(),
                refresh_token: "1//refresh_1".to_string(),
                expiry_timestamp: 1_900_000_000,
                id_token: Some("eyJ.id".to_string()),
                project_id: Some("gcp-proj-1".to_string()),
                oauth_client_key: "personal".to_string(),
                is_gcp_tos: false,
            },
            quota: None,
            proxy_mode: "custom".to_string(),
            egress_proxy_url: Some("http://127.0.0.1:7890".to_string()),
            disabled: false,
            disabled_reason: None,
            created_at: 100,
            last_used: 100,
        };
        let acc2 = GeminiAccount {
            id: "g-2".to_string(),
            email: "gemini-backup@example.com".to_string(),
            ..acc1.clone()
        };

        let state = GeminiPluginState {
            active_account_id: Some("g-1".to_string()),
            accounts: vec![acc1.clone(), acc2],
            ..Default::default()
        };
        save_gemini_state(&state).unwrap();
        assert_eq!(load_gemini_state().accounts.len(), 2);

        sync_account_to_dot_gemini_files(&acc1).unwrap();
        assert!(dot_gemini.join("oauth_creds.json").is_file());
        assert!(dot_gemini.join("google_accounts.json").is_file());
        assert!(dot_gemini.join("jetski-standalone-oauth-token").is_file());
        let read_back = read_dot_gemini_credential_files_in(&dot_gemini).unwrap();
        assert_eq!(read_back.email.as_deref(), Some("gemini-pro@example.com"));
        assert_eq!(read_back.refresh_token, "1//refresh_1");

        let export_file = tmp.path().join("exported-gemini.json");
        let count =
            export_gemini_accounts_to_file(Some(&["g-1".to_string()]), &export_file).unwrap();
        assert_eq!(count, 1);
        let exported_raw = std::fs::read_to_string(&export_file).unwrap();
        assert!(exported_raw.contains("gemini-pro@example.com"));
        assert!(!exported_raw.contains("gemini-backup@example.com"));

        set_gemini_accounts_path_for_tests(prev_acc);
        set_dot_gemini_dir_for_tests(prev_dot);
    }

    #[test]
    fn manages_gemini_mcp_config_crud_presets_and_preserves_unknown_fields() {
        let tmp = TempDir::new().unwrap();
        let mcp_path = tmp.path().join(".gemini/config/mcp_config.json");
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        std::fs::write(
            &mcp_path,
            r#"{"customRootFlag": true, "mcpServers": {"existing": {"command": "npx", "args": ["-y", "demo"], "customServerMeta": 42}}}"#,
        )
        .unwrap();

        let prev = set_gemini_mcp_config_path_for_tests(Some(mcp_path.clone()));

        let snap = upsert_gemini_mcp_server(
            GeminiMcpServerEntry {
                id: "remote-docs".to_string(),
                transport: McpTransport::Http,
                url: "https://mcp.example.com/sse".to_string(),
                headers: vec![McpKeyValue {
                    key: "Authorization".to_string(),
                    value: "Bearer secret".to_string(),
                }],
                enabled: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(snap.servers.len(), 2);

        let snap = set_gemini_mcp_server_enabled("existing", false, None).unwrap();
        let existing = snap.servers.iter().find(|s| s.id == "existing").unwrap();
        assert!(!existing.enabled);
        assert!(snap.raw_json.contains("\"customRootFlag\": true"));
        assert!(snap.raw_json.contains("\"customServerMeta\": 42"));

        let snap = install_bundled_mcp_preset("git", None).unwrap();
        assert!(snap.servers.iter().any(|s| s.id == "git" && s.bundled_helper));

        let snap = import_gemini_mcp_json(
            r#"{"mcpServers": {"imported-stdio": {"command": "uvx", "args": ["mcp-sqlite"]}}}"#,
            None,
        )
        .unwrap();
        assert!(snap.servers.iter().any(|s| s.id == "imported-stdio"));

        let snap = delete_gemini_mcp_server("remote-docs", None).unwrap();
        assert!(!snap.servers.iter().any(|s| s.id == "remote-docs"));
        assert_eq!(load_gemini_mcp_snapshot(None).unwrap().servers.len(), 3);

        set_gemini_mcp_config_path_for_tests(prev);
    }

    #[test]
    fn discovers_local_skills_in_dot_gemini_config_skills() {
        let tmp = TempDir::new().unwrap();
        let plugin_ws = tmp.path().join("plugin-ws");
        let dot_gemini = tmp.path().join(".gemini");
        let local_skill = dot_gemini.join("config/skills/my-gemini-skill");
        std::fs::create_dir_all(&local_skill).unwrap();
        std::fs::write(
            local_skill.join("SKILL.md"),
            "---\nname: My Gemini Skill\ndescription: Custom local Gemini skill\n---\n# Body\n",
        )
        .unwrap();

        let prev = set_gemini_skills_roots_for_tests(Some((plugin_ws, dot_gemini)));
        let snap = load_local_gemini_skills_snapshot();
        assert!(
            snap.skills
                .iter()
                .any(|s| s.id == "my-gemini-skill" && s.enabled)
        );
        set_gemini_skills_roots_for_tests(prev);
    }
}
