//! Google `/Applications/Gemini.app`（`com.google.GeminiMacOS`）服务商插件实现。
//!
//! 能力矩阵：
//! - `Gemini.app` 原生 Google OAuth PKCE (`S256`) 多账号登录、重新授权（需二次确认）、弹窗编辑、多选导出（文件 `0600` / 剪贴板）
//! - `Gemini.app` 独立 5h / 7d 额度与 AI 积分查询（`RobinService/GetUsageInfo`，与 Antigravity `cloudcode-pa` 物理独立）及点灯人（Lamplighter）`gemini` 实时监控
//! - `/Applications/Gemini.app` 原生 `--refresh_token` 一键账号切换 + 免 TUN 隔离代理启动 / 停止 / 重启
//! - `~/.gemini/config/mcp_config.json` 可视化 CRUD 与 5 个内置官方 `Contents/Helpers/*_mcp_server` 一键挂载
//! - `~/.gemini/config/skills/` 技能仓库安装、启停软链与备份恢复

pub mod accounts;
pub mod mcp;
pub mod oauth;
pub mod process;
pub mod quota;
pub mod skills;

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use swivox_plugin_api::{
    HostClientDetection, PluginCacheRootSpec, PluginDescriptor, PluginLamplighterAccount,
    PluginRuntimeSummary, ProviderPlugin,
};

use crate::accounts::{
    effective_dot_gemini_dir, effective_gemini_accounts_path, effective_proxy_for_gemini_account,
    ensure_fresh_gemini_account_token, load_gemini_state, update_cached_quota_from_lamplighter,
};
use crate::process::discover_gemini_installation;
use crate::quota::{GeminiQuotaSnapshot, fetch_native_gemini_quota};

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
            summary_zh: "Google /Applications/Gemini.app 原生客户端与内置 Code Mode (Helpers/agy) 多账号 OAuth、独立 5h/7d 额度监控、原生一键切号、免 TUN 代理启动、内置 MCP Server 与 Skills 管理。",
            summary_en: "Google /Applications/Gemini.app & bundled Code Mode (Helpers/agy) native OAuth, independent 5h/7d quota monitoring, native account switching, proxy-free launch, bundled MCP servers & Skills.",
            capabilities_zh: &[
                "Gemini 原生 OAuth PKCE 多账号",
                "Gemini 独立 5h / 7d 额度监控",
                "原生 --refresh_token 一键切号",
                "Gemini.app 免 TUN 代理启动",
                "5 个内置官方 MCP 一键挂载",
                "~/.gemini/config/skills 管理",
            ],
            capabilities_en: &[
                "Native Gemini OAuth PKCE Accounts",
                "Independent 5h / 7d Gemini Quota",
                "Native --refresh_token Switching",
                "Proxy-Free Isolated Launch",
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
            if acc.disabled || !acc.is_native_gemini_oauth() {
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
                cached_plan: acc
                    .quota
                    .as_ref()
                    .map(|q| q.subscription_tier.clone())
                    .filter(|s| !s.trim().is_empty()),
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

    async fn fetch_lamplighter_quota_json(
        &self,
        raw_account_id: &str,
        access_token: &str,
        proxy_override: Option<&str>,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        let snap = fetch_native_gemini_quota(access_token, proxy_override).await?;
        update_cached_quota_from_lamplighter(raw_account_id, snap.clone());
        Ok(Some(serde_json::to_value(snap)?))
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
        if let Ok(snap) = serde_json::from_value::<GeminiQuotaSnapshot>(quota_json.clone()) {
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
    use crate::oauth::GEMINI_MACOS_CLIENT_KEY;
    use crate::process::{
        GEMINI_MACOS_BUNDLE_ID, build_gemini_launch_args, inspect_gemini_bundle_at,
    };
    use crate::quota::decode_get_usage_info_response;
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
    fn decodes_robin_get_usage_info_protobuf_and_legacy_quota_compat() {
        fn push_varint(out: &mut Vec<u8>, mut v: u64) {
            loop {
                if (v & !0x7f) == 0 {
                    out.push(v as u8);
                    break;
                }
                out.push(((v & 0x7f) as u8) | 0x80);
                v >>= 7;
            }
        }
        fn push_len_field(out: &mut Vec<u8>, field_num: u64, payload: &[u8]) {
            push_varint(out, (field_num << 3) | 2);
            push_varint(out, payload.len() as u64);
            out.extend_from_slice(payload);
        }
        fn encode_timestamp(secs: u64) -> Vec<u8> {
            let mut ts = Vec::new();
            push_varint(&mut ts, 1 << 3);
            push_varint(&mut ts, secs);
            ts
        }
        fn encode_gxu_usage(pool_type: u64, pct_used: f32, reset_secs: u64, title: &str) -> Vec<u8> {
            let mut gxu = Vec::new();
            let ts = encode_timestamp(reset_secs);
            push_len_field(&mut gxu, 1, &ts);
            // field 2, wire_type 5 (float32)
            push_varint(&mut gxu, (2 << 3) | 5);
            gxu.extend_from_slice(&pct_used.to_le_bytes());
            push_len_field(&mut gxu, 3, title.as_bytes());

            let mut usage = Vec::new();
            push_varint(&mut usage, 1 << 3);
            push_varint(&mut usage, pool_type);
            push_len_field(&mut usage, 2, &gxu);
            usage
        }

        let mut resp = Vec::new();
        // user_tier = 2 (TIER_PRO)
        push_varint(&mut resp, 2 << 3);
        push_varint(&mut resp, 2);
        // GXU_FIVE_HOURLY (1): 25% used => 75% remaining
        let u5 = encode_gxu_usage(1, 25.0, 1_900_018_000, "5-hour limit");
        push_len_field(&mut resp, 3, &u5);
        // GXU_WEEKLY (2): 40% used => 60% remaining
        let u7 = encode_gxu_usage(2, 40.0, 1_900_600_000, "Weekly limit");
        push_len_field(&mut resp, 3, &u7);
        // OVERAGE_CREDITS (3): 850 credits remaining
        let mut cred_pool = Vec::new();
        push_varint(&mut cred_pool, 2 << 3);
        push_varint(&mut cred_pool, 850);
        push_varint(&mut cred_pool, 3 << 3);
        push_varint(&mut cred_pool, 1);
        let mut u_cred = Vec::new();
        push_varint(&mut u_cred, 1 << 3);
        push_varint(&mut u_cred, 3);
        push_len_field(&mut u_cred, 3, &cred_pool);
        push_len_field(&mut resp, 3, &u_cred);

        let snap = decode_get_usage_info_response(&resp).expect("decode Robin GetUsageInfo");
        assert_eq!(snap.subscription_tier, "PRO");
        assert_eq!(snap.raw_tier_name.as_deref(), Some("TIER_PRO"));
        let w5 = snap.five_hour.expect("5h gxu");
        assert!((w5.used_percent - 25.0).abs() < 1e-4);
        assert!((w5.remaining_percent - 75.0).abs() < 1e-4);
        assert_eq!(w5.reset_at, Some(1_900_018_000));
        let w7 = snap.weekly.expect("7d gxu");
        assert!((w7.remaining_percent - 60.0).abs() < 1e-4);
        let cred = snap.overage_credits.expect("overage credits");
        assert_eq!(cred.credits_remaining, 850);
        assert!(cred.use_overage_ai_credits);

        // 旧版误缓存的 Antigravity `groups` JSON 反序列化时自动忽略为 None，不报错、不混显
        let legacy_json = r#"{
            "id": "legacy-1",
            "email": "legacy@example.com",
            "token": {
                "accessToken": "ya29.old",
                "refreshToken": "1//old",
                "expiryTimestamp": 0,
                "oauthClientKey": "personal"
            },
            "quota": {
                "subscriptionTier": "PRO",
                "groups": [{"groupId": "claude", "displayName": "Claude / GPT"}]
            }
        }"#;
        let parsed: GeminiAccount = serde_json::from_str(legacy_json).expect("legacy compat");
        assert!(!parsed.is_native_gemini_oauth());
        assert!(parsed.quota.is_none());

        assert_eq!(
            build_gemini_launch_args(Some("1//native_rt")),
            vec!["--refresh_token=1//native_rt".to_string()]
        );
        assert!(build_gemini_launch_args(None).is_empty());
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
                oauth_client_key: GEMINI_MACOS_CLIENT_KEY.to_string(),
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
        assert!(acc1.is_native_gemini_oauth());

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

        let prev = set_gemini_mcp_config_path_for_tests(Some(mcp_path));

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
