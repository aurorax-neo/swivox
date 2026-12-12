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
pub mod session_vault;
pub mod skills;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::bail;
use async_trait::async_trait;
use serde_json::{Value, json};
use swivox_core::mcp_config::{McpKeyValue, McpTransport};
use swivox_core::skills::SkillRepo;
use swivox_plugin_api::{
    HealthCardItem, HostClientDetection, LaunchTargetStatus, PluginCacheRootSpec,
    PluginDescriptor, PluginLamplighterAccount, PluginRuntimeContext, PluginRuntimeSummary,
    ProviderPlugin, StandardAccountItem, StandardAccountsSnapshot, StandardActionResult,
    StandardExportResult, StandardLamplighterQuotaGroup, StandardLamplighterWindow,
    StandardLaunchOutcome, StandardMcpBundledPreset, StandardMcpKeyValue, StandardMcpServerEntry,
    StandardMcpSnapshot, StandardOAuthStartSession, StandardQuotaGroupBar, StandardQuotaWindowBar,
    StandardSkillBackupEntry, StandardSkillItem, StandardSkillRepoEntry, StandardSkillsSnapshot,
    StdioPluginHandler,
};

use crate::accounts::{
    GeminiAccount, GeminiAccountEditInput, GeminiPluginState, bind_runtime_data_dirs,
    capture_live_gemini_app_session_now, effective_dot_gemini_dir, effective_gemini_accounts_path,
    effective_proxy_for_gemini_account, effective_quota_proxy_for_gemini_account,
    ensure_fresh_gemini_account_token, load_gemini_state, update_cached_quota_from_lamplighter,
};
use crate::mcp::{GeminiMcpServerEntry, GeminiMcpSnapshot};
use crate::process::discover_gemini_installation;
use crate::quota::{GeminiQuotaSnapshot, fetch_native_gemini_quota, format_gemini_tier_badge};
use crate::session_vault::{
    account_has_bound_app_session, effective_app_sessions_root, purge_all_session_vaults,
};
use crate::skills::GeminiSkillsSnapshot;

pub fn bind_gemini_runtime_context(ctx: &PluginRuntimeContext) {
    bind_runtime_data_dirs(&ctx.data_dir, &ctx.swivox_dir);
}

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
                "~/.gemini 凭据同步与隔离重启",
                "Gemini.app 免 TUN 代理启动",
                "5 个内置官方 MCP 一键挂载",
                "~/.gemini/config/skills 管理",
            ],
            capabilities_en: &[
                "Native Gemini OAuth PKCE Accounts",
                "Independent 5h / 7d Gemini Quota",
                "~/.gemini Sync & Isolated Restart",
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
        capture_live_gemini_app_session_now(false);
        let state = load_gemini_state();
        let install = discover_gemini_installation(Some(&state.custom_app_path));
        let active_acc = state
            .active_account_id
            .as_deref()
            .and_then(|id| state.accounts.iter().find(|a| a.id == id))
            .or_else(|| state.accounts.first());
        let active_session_bound = active_acc
            .is_some_and(|acc| account_has_bound_app_session(&acc.id, Some(&state)));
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

        let target_status = LaunchTargetStatus {
            key: "main".to_string(),
            label_zh: "Gemini.app".to_string(),
            label_en: "Gemini.app".to_string(),
            found: install.found,
            running: install.running,
            path: install.bundle_path.clone(),
            version: install.version.clone(),
            pid: install.pid,
            extra_badge: extra_badge.clone(),
            custom_path_value: state.custom_app_path.clone(),
        };
        let health_cards = vec![
            HealthCardItem {
                id: "gemini-app".to_string(),
                title_zh: "Gemini.app 客户端".to_string(),
                title_en: "Gemini.app Client".to_string(),
                detail: install
                    .bundle_path
                    .clone()
                    .unwrap_or_else(|| "/Applications/Gemini.app 未安装".to_string()),
                status: if install.running {
                    "running".to_string()
                } else if install.found {
                    "found".to_string()
                } else {
                    "missing".to_string()
                },
            },
            HealthCardItem {
                id: "gemini-codemode".to_string(),
                title_zh: "内置 Code Mode (Helpers/agy)".to_string(),
                title_en: "Bundled Code Mode (Helpers/agy)".to_string(),
                detail: install
                    .agy_helper_path
                    .clone()
                    .unwrap_or_else(|| "未检测到内置 agy 辅助进程".to_string()),
                status: if install.code_mode_agy_running {
                    "running".to_string()
                } else if install.agy_helper_path.is_some() {
                    "ready".to_string()
                } else {
                    "missing".to_string()
                },
            },
            HealthCardItem {
                id: "gemini-accounts".to_string(),
                title_zh: "Gemini 原生账号与客户端会话".to_string(),
                title_en: "Gemini Accounts & Client Session".to_string(),
                detail: if state.accounts.is_empty() {
                    "尚未添加任何 Gemini 账号".to_string()
                } else if active_session_bound {
                    format!(
                        "已配置 {} 个账号 · Gemini.app 客户端登录态已绑定（支持免登录热切）",
                        state.accounts.len()
                    )
                } else {
                    format!(
                        "已配置 {} 个账号 · 首次启动请在 Gemini.app 窗口点击一次「登录」完成会话绑定",
                        state.accounts.len()
                    )
                },
                status: if state.accounts.is_empty() || !active_session_bound {
                    "warn".to_string()
                } else {
                    "ok".to_string()
                },
            },
        ];

        HostClientDetection {
            found: install.found,
            running: install.running,
            version: install.version,
            path: install.bundle_path,
            extra_badge,
            targets: vec![target_status],
            health_cards,
            launch_conflict: false,
            launch_conflict_note_zh: None,
            launch_conflict_note_en: None,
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
        purge_all_session_vaults(&effective_app_sessions_root());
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
            let proxy_spec = effective_quota_proxy_for_gemini_account(Some(acc), &state)
                .ok()
                .flatten();
            out.push(PluginLamplighterAccount {
                client_id: "gemini".to_string(),
                account_key: format!("swivox_gemini:{}", acc.id),
                provider: "gemini".to_string(),
                email: acc.email.clone(),
                note_name: acc.label.clone().or_else(|| acc.name.clone()),
                source_kind: "swivox_gemini".to_string(),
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

fn gemini_tier_tone(tier: &str) -> &'static str {
    match tier.trim().to_ascii_uppercase().as_str() {
        "ULTRA" | "ULTRA_NEON" => "good",
        "PRO" | "EXPANDED" | "NEON" => "info",
        "PLUS" | "LITE" => "warn",
        _ => "secondary",
    }
}

fn map_gemini_account_to_standard(
    acc: &GeminiAccount,
    state: &GeminiPluginState,
) -> StandardAccountItem {
    let is_native = acc.is_native_gemini_oauth();
    let session_bound = account_has_bound_app_session(&acc.id, Some(state));
    let tier_raw = acc
        .quota
        .as_ref()
        .map(|q| q.subscription_tier.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("BASIC");
    let mut windows = Vec::new();
    let mut extra_badges = Vec::new();
    let mut quota_error = None;
    let mut empty_hint_zh = None;
    let mut empty_hint_en = None;

    if !is_native {
        empty_hint_zh = Some("请点击右上角「重新授权」使用 Gemini.app 原生客户端登录后拉取独立额度".to_string());
        empty_hint_en = Some("Click Re-auth to sign in with native Gemini.app OAuth for independent quota.".to_string());
    } else if let Some(ref q) = acc.quota {
        quota_error = q.fetch_error.clone();
        if let Some(ref w5) = q.five_hour {
            windows.push(StandardQuotaWindowBar {
                id: "five-hour".to_string(),
                short_label: "5H".to_string(),
                remaining_percent: w5.remaining_percent,
                reset_at: w5.reset_at,
                window_active: None,
            });
        }
        if let Some(ref w7) = q.weekly {
            windows.push(StandardQuotaWindowBar {
                id: "seven-day".to_string(),
                short_label: "7D".to_string(),
                remaining_percent: w7.remaining_percent,
                reset_at: w7.reset_at,
                window_active: None,
            });
        }
        if let Some(ref ov) = q.overage_credits {
            extra_badges.push(format!("AI Credits: {}", ov.credits_remaining));
        }
        if windows.is_empty() && quota_error.is_none() {
            empty_hint_zh = Some("该订阅等级暂无窗口制配额上限或点击刷新拉取最新独立额度".to_string());
            empty_hint_en = Some("No windowed cap reported for this tier; click Refresh to query latest usage.".to_string());
        }
    } else {
        empty_hint_zh = Some("点击刷新拉取 Gemini.app 独立 5h / 7d 实时额度".to_string());
        empty_hint_en = Some("Click Refresh to fetch independent Gemini.app 5h / 7d quota.".to_string());
    }

    let mut extra_meta = Vec::new();
    if session_bound {
        extra_meta.push("Gemini.app 会话：已绑定（免登录热切）".to_string());
    } else {
        extra_meta.push("Gemini.app 会话：待首次客户端内登录绑定".to_string());
    }
    extra_meta.push(format!("~/.gemini: {}", effective_dot_gemini_dir().display()));

    StandardAccountItem {
        id: acc.id.clone(),
        email: acc.email.clone(),
        name: acc.name.clone(),
        label: acc.label.clone(),
        tier_label: format_gemini_tier_badge(tier_raw).to_string(),
        tier_tone: gemini_tier_tone(tier_raw).to_string(),
        needs_reauth: !is_native,
        reauth_warning_zh: (!is_native).then(|| {
            "旧版非原生凭据（需重新授权以支持 Gemini 独立额度与一键切号）".to_string()
        }),
        reauth_warning_en: (!is_native).then(|| {
            "Legacy non-native credential (Re-auth required for Gemini independent quota & account switching)".to_string()
        }),
        oauth_client_key: acc.token.oauth_client_key.clone(),
        project_id: acc.token.project_id.clone(),
        extra_meta,
        proxy_mode: acc.proxy_mode.clone(),
        egress_proxy_url: acc.egress_proxy_url.clone(),
        disabled: acc.disabled,
        disabled_reason: acc.disabled_reason.clone(),
        quota_groups: vec![StandardQuotaGroupBar {
            group_id: "gemini_robin".to_string(),
            display_name: "Gemini".to_string(),
            windows,
            extra_badges,
            empty_hint_zh,
            empty_hint_en,
        }],
        quota_error,
    }
}

pub fn build_standard_gemini_accounts_snapshot() -> StandardAccountsSnapshot {
    capture_live_gemini_app_session_now(false);
    let state = load_gemini_state();
    let active_acc = state
        .active_account_id
        .as_deref()
        .and_then(|id| state.accounts.iter().find(|a| a.id == id));
    let eff_proxy = effective_proxy_for_gemini_account(active_acc, &state)
        .ok()
        .flatten()
        .unwrap_or_else(|| "system (direct)".to_string());

    let mut effective_proxy_by_target = BTreeMap::new();
    effective_proxy_by_target.insert("main".to_string(), eff_proxy);

    let mut custom_paths_by_target = BTreeMap::new();
    custom_paths_by_target.insert("main".to_string(), state.custom_app_path.clone());

    let accounts = state
        .accounts
        .iter()
        .map(|acc| map_gemini_account_to_standard(acc, &state))
        .collect();

    StandardAccountsSnapshot {
        active_account_id: state.active_account_id.clone(),
        accounts,
        launch_proxy_mode: state.launch_proxy_mode,
        launch_proxy_url: state.launch_proxy_url,
        effective_proxy_by_target,
        custom_paths_by_target,
        custom_cards: Vec::new(),
    }
}

fn map_gemini_quota_to_lamplighter_groups(
    snap: &GeminiQuotaSnapshot,
) -> Vec<StandardLamplighterQuotaGroup> {
    let mut wins = Vec::new();
    if let Some(ref w5) = snap.five_hour {
        wins.push(StandardLamplighterWindow {
            id: "five-hour".to_string(),
            short_label: "5h".to_string(),
            display_label: "5 小时".to_string(),
            is_five_hour: true,
            remaining_percent: w5.remaining_percent.clamp(0.0, 100.0),
            reset_at: w5.reset_at,
            window_active: None,
        });
    }
    if let Some(ref w7) = snap.weekly {
        wins.push(StandardLamplighterWindow {
            id: "seven-day".to_string(),
            short_label: "7d".to_string(),
            display_label: "7 天".to_string(),
            is_five_hour: false,
            remaining_percent: w7.remaining_percent.clamp(0.0, 100.0),
            reset_at: w7.reset_at,
            window_active: None,
        });
    }
    vec![StandardLamplighterQuotaGroup {
        raw_group_key: "gemini:main".to_string(),
        source_label: "Gemini".to_string(),
        windows: wins,
        detected_plan: (!snap.subscription_tier.trim().is_empty())
            .then(|| snap.subscription_tier.clone()),
        fetched_at: snap.fetched_at,
    }]
}

fn map_gemini_mcp_to_standard(snap: GeminiMcpSnapshot) -> StandardMcpSnapshot {
    StandardMcpSnapshot {
        config_path: snap.config_path,
        servers: snap
            .servers
            .into_iter()
            .map(|s| StandardMcpServerEntry {
                id: s.id,
                transport: match s.transport {
                    McpTransport::Stdio => "stdio".to_string(),
                    McpTransport::Http => "http".to_string(),
                },
                command: s.command,
                args: s.args,
                env: s
                    .env
                    .into_iter()
                    .map(|kv| StandardMcpKeyValue {
                        key: kv.key,
                        value: kv.value,
                    })
                    .collect(),
                url: s.url,
                headers: s
                    .headers
                    .into_iter()
                    .map(|kv| StandardMcpKeyValue {
                        key: kv.key,
                        value: kv.value,
                    })
                    .collect(),
                cwd: (!s.cwd.trim().is_empty()).then_some(s.cwd),
                enabled: s.enabled,
                bundled_helper: s.bundled_helper,
            })
            .collect(),
        presets: snap
            .bundled_presets
            .into_iter()
            .map(|p| StandardMcpBundledPreset {
                preset_id: p.preset_id,
                binary_name: p.binary_name,
                binary_path: p.binary_path,
                description_zh: p.description_zh,
                description_en: p.description_en,
                available: p.available_on_disk,
                installed: p.installed,
            })
            .collect(),
        raw_json: snap.raw_json,
    }
}

fn map_standard_mcp_entry_to_gemini(entry: StandardMcpServerEntry) -> GeminiMcpServerEntry {
    GeminiMcpServerEntry {
        id: entry.id,
        transport: if entry.transport.eq_ignore_ascii_case("http") {
            McpTransport::Http
        } else {
            McpTransport::Stdio
        },
        command: entry.command,
        args: entry.args,
        env: entry
            .env
            .into_iter()
            .map(|kv| McpKeyValue {
                key: kv.key,
                value: kv.value,
            })
            .collect(),
        cwd: entry.cwd.unwrap_or_default(),
        url: entry.url,
        headers: entry
            .headers
            .into_iter()
            .map(|kv| McpKeyValue {
                key: kv.key,
                value: kv.value,
            })
            .collect(),
        enabled: entry.enabled,
        bundled_helper: entry.bundled_helper,
    }
}

fn map_gemini_skills_to_standard(snap: GeminiSkillsSnapshot) -> StandardSkillsSnapshot {
    let ssot = crate::skills::gemini_skills_manager()
        .linked_dir()
        .display()
        .to_string();
    StandardSkillsSnapshot {
        skills_dir: snap.skills_dir,
        ssot_dir: ssot,
        repos: snap
            .repos
            .into_iter()
            .map(|r| StandardSkillRepoEntry {
                owner: r.owner,
                name: r.name,
                branch: r.branch,
                subdir: r.subdir,
                enabled: r.enabled,
            })
            .collect(),
        skills: snap
            .skills
            .into_iter()
            .map(|s| StandardSkillItem {
                id: s.id,
                name: s.name,
                description: s.description,
                installed: s.installed,
                enabled: s.enabled,
                bundled: s.bundled,
                update_available: s.update_available,
                source_label: s.repo_key.clone(),
                repo_key: s.repo_key,
                repo_path: s.repo_path,
                local_path: None,
            })
            .collect(),
        backups: snap
            .backups
            .into_iter()
            .map(|b| StandardSkillBackupEntry {
                backup_id: b.id,
                skill_id: b.skill_id,
                skill_name: b.name,
                backed_up_at: b.backed_up_at,
                created_at_ms: 0,
                backup_path: String::new(),
            })
            .collect(),
        warnings: snap.warnings,
    }
}

pub struct GeminiStdioRpcHandler;

#[async_trait]
impl StdioPluginHandler for GeminiStdioRpcHandler {
    async fn handle(
        &self,
        method: &str,
        params: Value,
        ctx: &PluginRuntimeContext,
    ) -> anyhow::Result<Value> {
        bind_gemini_runtime_context(ctx);
        let provider = GeminiProviderPlugin;

        match method {
            "host.detect" => Ok(serde_json::to_value(provider.detect_host_installation())?),
            "host.runtime_summary" => Ok(serde_json::to_value(provider.runtime_summary())?),
            "host.cache_roots" => Ok(serde_json::to_value(provider.cache_roots())?),
            "host.launch" => {
                let restart = params
                    .get("restartIfRunning")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let out = crate::accounts::launch_active_gemini_client(restart).await?;
                let has_accounts = !load_gemini_state().accounts.is_empty();
                let proxy_desc = out.proxy_applied.as_deref().unwrap_or("system (direct)");
                let action_zh = if out.restarted { "已重启" } else { "已启动" };
                let action_en = if out.restarted { "Restarted" } else { "Launched" };
                let (msg_zh, msg_en) = if out.account_injected {
                    (
                        format!("{action_zh} Gemini.app（代理：{proxy_desc}，已恢复当前激活账号原生登录态）。"),
                        format!("{action_en} Gemini.app (proxy: {proxy_desc}, restored native signed-in session)."),
                    )
                } else if has_accounts {
                    (
                        format!(
                            "{action_zh} Gemini.app（代理：{proxy_desc}）：该账号尚未绑定客户端加密会话，请在弹出的「登录 Gemini」窗口点击一次「登录」，Swivox 将自动捕获绑定，后续启动与切号均免登录直达。"
                        ),
                        format!(
                            "{action_en} Gemini.app (proxy: {proxy_desc}): click \"Sign in\" once in the Gemini window to bind its encrypted session; subsequent launches and switches will sign in automatically."
                        ),
                    )
                } else {
                    (
                        format!("{action_zh} Gemini.app（代理：{proxy_desc}）。"),
                        format!("{action_en} Gemini.app (proxy: {proxy_desc})."),
                    )
                };
                Ok(serde_json::to_value(StandardLaunchOutcome {
                    restarted: out.restarted,
                    proxy_applied: out.proxy_applied,
                    message_zh: msg_zh,
                    message_en: msg_en,
                })?)
            }
            "host.stop" => {
                let custom_path = load_gemini_state().custom_app_path;
                let cnt = tokio::task::spawn_blocking(move || {
                    crate::process::stop_gemini_app(Some(&custom_path))
                })
                .await??;
                capture_live_gemini_app_session_now(true);
                let (msg_zh, msg_en) = if cnt > 0 {
                    (
                        "已停止 Gemini.app 及内置辅助进程，并归档当前登录会话。".to_string(),
                        "Stopped Gemini.app and archived active client session.".to_string(),
                    )
                } else {
                    (
                        "Gemini.app 当前未运行。".to_string(),
                        "Gemini.app is not currently running.".to_string(),
                    )
                };
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: msg_zh,
                    message_en: msg_en,
                    accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                    detect: Some(provider.detect_host_installation()),
                })?)
            }
            "lifecycle.purge_data" => {
                purge_all_session_vaults(&effective_app_sessions_root());
                let acc_path = effective_gemini_accounts_path();
                if acc_path.is_file() {
                    let _ = std::fs::remove_file(&acc_path);
                }
                let legacy_acc = if !ctx.swivox_dir.as_os_str().is_empty() {
                    ctx.swivox_dir.join("plugins/gemini/accounts.json")
                } else {
                    swivox_core::paths::default_gemini_plugin_accounts_path()
                };
                if legacy_acc.is_file() {
                    let _ = std::fs::remove_file(&legacy_acc);
                }
                if !ctx.data_dir.as_os_str().is_empty() {
                    let s = ctx.data_dir.join("skills-state.json");
                    if s.is_file() {
                        let _ = std::fs::remove_file(&s);
                    }
                }
                Ok(json!({ "purged": true }))
            }
            "accounts.snapshot" => Ok(serde_json::to_value(
                build_standard_gemini_accounts_snapshot(),
            )?),
            "accounts.oauth_start" => {
                let client_key = params.get("clientKey").and_then(Value::as_str);
                let reauth_id = params.get("reauthAccountId").and_then(Value::as_str);
                let sess = crate::accounts::start_gemini_oauth(client_key, reauth_id).await?;
                Ok(serde_json::to_value(StandardOAuthStartSession {
                    login_id: sess.login_id,
                    verification_uri: sess.verification_uri,
                    callback_url: sess.callback_url,
                    client_key: sess.client_key,
                })?)
            }
            "accounts.oauth_wait" => {
                let login_id = params
                    .get("loginId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let target_id = params.get("targetAccountId").and_then(Value::as_str);
                let target_email = target_id.and_then(|id| {
                    load_gemini_state()
                        .accounts
                        .into_iter()
                        .find(|a| a.id == id)
                        .map(|a| a.email)
                });
                let acc = crate::accounts::complete_gemini_oauth_wait(login_id, target_id).await?;
                let (msg_zh, msg_en) = match target_email {
                    Some(exp) if acc.email.eq_ignore_ascii_case(&exp) => (
                        format!("已重新授权 Gemini 账号：{}，令牌与独立额度已更新。", acc.email),
                        format!("Re-authorized Gemini account: {}.", acc.email),
                    ),
                    Some(exp) => (
                        format!(
                            "已完成授权「{}」（与原目标账号「{}」不同，已按实际授权邮箱保存/更新）。",
                            acc.email, exp
                        ),
                        format!("Authorized {} (updated by actual Google email).", acc.email),
                    ),
                    None => (
                        format!("已成功添加 Gemini 账号：{}", acc.email),
                        format!("Added Gemini account: {}", acc.email),
                    ),
                };
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: msg_zh,
                    message_en: msg_en,
                    accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                    detect: Some(provider.detect_host_installation()),
                })?)
            }
            "accounts.oauth_manual" => {
                let raw_input = params
                    .get("rawInput")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let target_id = params.get("targetAccountId").and_then(Value::as_str);
                let acc =
                    crate::accounts::complete_gemini_oauth_manual(raw_input, target_id).await?;
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: format!("已验证回调并保存 Gemini 账号：{}", acc.email),
                    message_en: format!("Verified callback and saved Gemini account: {}", acc.email),
                    accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                    detect: Some(provider.detect_host_installation()),
                })?)
            }
            "accounts.oauth_cancel" => {
                crate::accounts::cancel_gemini_oauth();
                Ok(json!({ "cancelled": true }))
            }
            "accounts.import_tokens" => {
                let raw_text = params
                    .get("rawText")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let list = crate::accounts::import_gemini_tokens_payload(raw_text).await?;
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: format!("已成功导入 {} 个 Gemini 账号。", list.len()),
                    message_en: format!("Imported {} Gemini account(s).", list.len()),
                    accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                    detect: None,
                })?)
            }
            "accounts.export" => {
                let ids: Option<Vec<String>> = params
                    .get("accountIds")
                    .and_then(|v| serde_json::from_value(v.clone()).ok());
                if let Some(fp) = params
                    .get("filePath")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    let count =
                        crate::accounts::export_gemini_accounts_to_file(ids.as_deref(), Path::new(fp))?;
                    Ok(serde_json::to_value(StandardExportResult {
                        json: String::new(),
                        count,
                    })?)
                } else {
                    let (json_str, count) =
                        crate::accounts::export_gemini_accounts_json(ids.as_deref())?;
                    Ok(serde_json::to_value(StandardExportResult {
                        json: json_str,
                        count,
                    })?)
                }
            }
            "accounts.switch" => {
                let account_id = params
                    .get("accountId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let mode = params
                    .get("mode")
                    .and_then(Value::as_str)
                    .unwrap_or("restart");
                let restart_app = mode != "default_only";
                let outcome =
                    crate::accounts::switch_gemini_account(account_id, restart_app).await?;
                let (msg_zh, msg_en) = if outcome.restarted_app {
                    if outcome.app_session_restored {
                        (
                            outcome.main_window_sso_note.clone(),
                            format!(
                                "Restored {} native Gemini.app session, synced ~/.gemini/, and restarted Gemini.app.",
                                outcome.account.email
                            ),
                        )
                    } else {
                        (
                            outcome.main_window_sso_note.clone(),
                            format!(
                                "Synced {} to ~/.gemini/ and launched Gemini.app: click \"Sign in\" once in Gemini.app to bind its encrypted session for future 1-click hot switching.",
                                outcome.account.email
                            ),
                        )
                    }
                } else {
                    (
                        outcome.main_window_sso_note.clone(),
                        format!(
                            "Set {} as active Gemini account and synced ~/.gemini/.",
                            outcome.account.email
                        ),
                    )
                };
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: msg_zh,
                    message_en: msg_en,
                    accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                    detect: Some(provider.detect_host_installation()),
                })?)
            }
            "accounts.refresh_quota" => {
                let account_id = params
                    .get("accountId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                crate::accounts::refresh_gemini_account_quota(account_id).await?;
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: "已刷新 Gemini 独立实时额度。".to_string(),
                    message_en: "Refreshed Gemini independent quota.".to_string(),
                    accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                    detect: None,
                })?)
            }
            "accounts.refresh_all_quotas" => {
                let results = crate::accounts::refresh_all_gemini_quotas().await;
                let ok_cnt = results.iter().filter(|(_, r)| r.is_ok()).count();
                let fail_cnt = results.len().saturating_sub(ok_cnt);
                let first_err = results.iter().find_map(|(_, r)| r.as_ref().err().cloned());
                if ok_cnt == 0
                    && let Some(err) = first_err
                {
                    bail!("{err}");
                }
                let (msg_zh, msg_en) = match first_err {
                    None => (
                        format!("已刷新全部 {ok_cnt} 个 Gemini 账号独立额度。"),
                        format!("Refreshed all {ok_cnt} Gemini account quotas."),
                    ),
                    Some(err) => (
                        format!(
                            "Gemini 独立额度刷新完成：成功 {ok_cnt} 个，失败 {fail_cnt} 个（{err}）。"
                        ),
                        format!("Quota refresh complete: {ok_cnt} succeeded, {fail_cnt} failed."),
                    ),
                };
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: msg_zh,
                    message_en: msg_en,
                    accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                    detect: None,
                })?)
            }
            "accounts.update" => {
                let input: GeminiAccountEditInput = serde_json::from_value(params)?;
                crate::accounts::update_gemini_account(input)?;
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: "已保存 Gemini 账号设置。".to_string(),
                    message_en: "Saved Gemini account settings.".to_string(),
                    accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                    detect: None,
                })?)
            }
            "accounts.delete" => {
                let account_id = params
                    .get("accountId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                crate::accounts::delete_gemini_account(account_id)?;
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: "已删除 Gemini 账号。".to_string(),
                    message_en: "Deleted Gemini account.".to_string(),
                    accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                    detect: None,
                })?)
            }
            "enhance.save_settings" => {
                let proxy_mode = params
                    .get("launchProxyMode")
                    .and_then(Value::as_str)
                    .unwrap_or("inherit")
                    .to_string();
                let proxy_url = params
                    .get("launchProxyUrl")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let custom_app_path = params
                    .get("customPathsByTarget")
                    .and_then(|m| m.get("main"))
                    .and_then(Value::as_str)
                    .or_else(|| params.get("customAppPath").and_then(Value::as_str))
                    .unwrap_or_default()
                    .to_string();
                crate::accounts::update_gemini_launch_settings(
                    custom_app_path,
                    proxy_mode,
                    proxy_url,
                )?;
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: "已保存 Gemini.app 启动路径与免 TUN 隔离代理设置。".to_string(),
                    message_en: "Saved Gemini.app launch path and proxy settings.".to_string(),
                    accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                    detect: Some(provider.detect_host_installation()),
                })?)
            }
            "mcp.snapshot" => {
                let custom = load_gemini_state().custom_app_path;
                let snap = crate::mcp::load_gemini_mcp_snapshot(Some(&custom))?;
                Ok(serde_json::to_value(map_gemini_mcp_to_standard(snap))?)
            }
            "mcp.upsert" => {
                let custom = load_gemini_state().custom_app_path;
                let entry_val = params.get("server").cloned().unwrap_or(params);
                let std_entry: StandardMcpServerEntry = serde_json::from_value(entry_val)?;
                let snap = crate::mcp::upsert_gemini_mcp_server(
                    map_standard_mcp_entry_to_gemini(std_entry),
                    Some(&custom),
                )?;
                Ok(serde_json::to_value(map_gemini_mcp_to_standard(snap))?)
            }
            "mcp.toggle" => {
                let custom = load_gemini_state().custom_app_path;
                let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
                let enabled = params
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let snap =
                    crate::mcp::set_gemini_mcp_server_enabled(id, enabled, Some(&custom))?;
                Ok(serde_json::to_value(map_gemini_mcp_to_standard(snap))?)
            }
            "mcp.delete" => {
                let custom = load_gemini_state().custom_app_path;
                let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
                let snap = crate::mcp::delete_gemini_mcp_server(id, Some(&custom))?;
                Ok(serde_json::to_value(map_gemini_mcp_to_standard(snap))?)
            }
            "mcp.install_preset" => {
                let custom = load_gemini_state().custom_app_path;
                let preset_id = params
                    .get("presetId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let snap = crate::mcp::install_bundled_mcp_preset(preset_id, Some(&custom))?;
                Ok(serde_json::to_value(map_gemini_mcp_to_standard(snap))?)
            }
            "mcp.import_json" => {
                let custom = load_gemini_state().custom_app_path;
                let raw_json = params
                    .get("rawJson")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let snap = crate::mcp::import_gemini_mcp_json(raw_json, Some(&custom))?;
                Ok(serde_json::to_value(map_gemini_mcp_to_standard(snap))?)
            }
            "skills.snapshot" => {
                let force_remote = params
                    .get("forceRemote")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let snap = crate::skills::refresh_gemini_skills_snapshot(force_remote).await;
                Ok(serde_json::to_value(map_gemini_skills_to_standard(snap))?)
            }
            "skills.install" => {
                let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
                let repo_key = params
                    .get("repoKey")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let repo_path = params
                    .get("repoPath")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let snap = crate::skills::install_gemini_skill(id, repo_key, repo_path).await?;
                Ok(serde_json::to_value(map_gemini_skills_to_standard(snap))?)
            }
            "skills.toggle" => {
                let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
                let enabled = params
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let snap = crate::skills::set_gemini_skill_enabled(id, enabled)?;
                Ok(serde_json::to_value(map_gemini_skills_to_standard(snap))?)
            }
            "skills.uninstall" => {
                let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
                let snap = crate::skills::uninstall_gemini_skill(id)?;
                Ok(serde_json::to_value(map_gemini_skills_to_standard(snap))?)
            }
            "skills.restore_backup" => {
                let backup_id = params
                    .get("backupId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let snap = crate::skills::restore_gemini_skill_backup(backup_id)?;
                Ok(serde_json::to_value(map_gemini_skills_to_standard(snap))?)
            }
            "skills.delete_backup" => {
                let backup_id = params
                    .get("backupId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let snap = crate::skills::delete_gemini_skill_backup(backup_id)?;
                Ok(serde_json::to_value(map_gemini_skills_to_standard(snap))?)
            }
            "skills.upsert_repo" => {
                let repo_val = params.get("repo").cloned().unwrap_or(params);
                let std_repo: StandardSkillRepoEntry = serde_json::from_value(repo_val)?;
                let snap = crate::skills::upsert_gemini_skill_repo(SkillRepo {
                    owner: std_repo.owner,
                    name: std_repo.name,
                    branch: if std_repo.branch.trim().is_empty() {
                        "main".to_string()
                    } else {
                        std_repo.branch
                    },
                    subdir: std_repo.subdir,
                    enabled: std_repo.enabled,
                })?;
                Ok(serde_json::to_value(map_gemini_skills_to_standard(snap))?)
            }
            "skills.delete_repo" => {
                let repo_key = params
                    .get("repoKey")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let snap = crate::skills::delete_gemini_skill_repo(repo_key)?;
                Ok(serde_json::to_value(map_gemini_skills_to_standard(snap))?)
            }
            "lamplighter.accounts" => {
                Ok(serde_json::to_value(provider.collect_lamplighter_accounts())?)
            }
            "lamplighter.refresh_token" => {
                let raw_id = params
                    .get("rawAccountId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let force = params.get("force").and_then(Value::as_bool).unwrap_or(false);
                let proxy = params.get("proxyOverride").and_then(Value::as_str);
                let tok = provider
                    .refresh_lamplighter_account_token(raw_id, force, proxy)
                    .await?;
                Ok(serde_json::to_value(tok)?)
            }
            "lamplighter.fetch_quota" => {
                let raw_id = params
                    .get("rawAccountId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let token = params
                    .get("accessToken")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let proxy = params.get("proxyOverride").and_then(Value::as_str);
                let snap = fetch_native_gemini_quota(token, proxy).await?;
                update_cached_quota_from_lamplighter(raw_id, snap.clone());
                Ok(serde_json::to_value(map_gemini_quota_to_lamplighter_groups(
                    &snap,
                ))?)
            }
            other => bail!("Gemini 插件不支持的 RPC 方法: {other}"),
        }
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

        assert!(build_gemini_launch_args(Some("1//native_rt")).is_empty());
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
