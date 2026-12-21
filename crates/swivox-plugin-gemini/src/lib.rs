//! Google `/Applications/Gemini.app`（`com.google.GeminiMacOS`）服务商插件实现。
//!
//! 能力矩阵：
//! - `Gemini.app` 原生 Google OAuth PKCE (`S256`) 多账号登录、重新授权（需二次确认）、弹窗编辑、多选导出（文件 `0600` / 剪贴板）
//! - `Gemini.app` 独立 5h / 7d 额度与 AI 积分查询（`RobinService/GetUsageInfo`，与 Antigravity `cloudcode-pa` 物理独立）及点灯人（Lamplighter）`gemini` 实时监控
//! - `/Applications/Gemini.app` 原生加密凭据热切与会话保险库 + 免 TUN 隔离代理启动 / 停止 / 重启 + 禁止开机自启动守护
//! - `~/.gemini/config/mcp_config.json` 可视化 CRUD、5 个内置官方 `Contents/Helpers/*_mcp_server` 一键挂载与内置 HTTP/SSE 转 Stdio 协议桥接
//! - `~/.gemini/config/skills/` 技能仓库安装、启停软链与备份恢复

pub mod accounts;
pub mod argo_crypt;
pub mod autostart;
pub mod mcp;
pub mod oauth;
pub mod process;
pub mod proxy_bridge;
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
    StandardCustomActionSpec, StandardCustomCard, StandardExportResult,
    StandardLamplighterQuotaGroup, StandardLamplighterWindow, StandardLaunchOutcome,
    StandardMcpBundledPreset, StandardMcpKeyValue, StandardMcpServerEntry, StandardMcpSnapshot,
    StandardOAuthStartSession, StandardQuotaGroupBar, StandardQuotaWindowBar,
    StandardSkillBackupEntry, StandardSkillItem, StandardSkillRepoEntry, StandardSkillsSnapshot,
    StdioPluginHandler,
};

use crate::accounts::{
    GeminiAccount, GeminiAccountEditInput, GeminiPluginState, bind_runtime_data_dirs,
    bind_runtime_plugin_dir, capture_live_gemini_app_session_now, effective_dot_gemini_dir,
    effective_gemini_accounts_path, effective_proxy_for_gemini_account,
    ensure_fresh_gemini_account_token, load_gemini_state, reset_active_account_session_vault, set_gemini_disable_autostart,
    set_gemini_proxy_bridge_dns_enabled, set_gemini_proxy_bridge_mode,
    sync_or_capture_live_gemini_session_detailed, sync_running_proxy_bridge_for_current_state,
    update_cached_quota_from_lamplighter,
};
use crate::argo_crypt::gemini_safe_storage_available_silent;
use crate::autostart::{
    apply_disable_gemini_autostart, enforce_gemini_autostart_guard_if_enabled,
    inspect_gemini_autostart_status,
};
use crate::mcp::{GeminiMcpServerEntry, GeminiMcpSnapshot};
use crate::process::discover_gemini_installation;
use crate::proxy_bridge::{
    PROXY_BRIDGE_RELEASES_URL, ProxyBridgeStartOutcome, ProxyBridgeStatus,
    build_macos_gemini_process_pattern, build_win_linux_gemini_process_pattern,
    current_platform_download_hint_zh, current_platform_engine_label,
    current_platform_engine_label_en, diagnose_gemini_proxy_environment,
    download_and_launch_proxy_bridge_installer, ensure_proxy_bridge_for_gemini,
    inspect_proxy_bridge_status, open_macos_system_extension_settings, open_proxy_bridge_releases_in_browser,
    probe_gemini_oauth_connectivity, purge_proxy_bridge_artifacts, quit_proxy_bridge_gui,
    redact_proxy_url_for_display, stop_managed_proxy_bridge,
};
use crate::quota::{GeminiQuotaSnapshot, fetch_native_gemini_quota, format_gemini_tier_badge};
use crate::session_vault::{
    account_has_bound_app_session, effective_app_sessions_root, extract_jwt_sub,
    live_app_has_authenticated_session, live_session_owner_account_id, purge_all_session_vaults,
    read_live_gemini_app_gaia_id,
};
use crate::skills::GeminiSkillsSnapshot;

pub fn bind_gemini_runtime_context(ctx: &PluginRuntimeContext) {
    bind_runtime_data_dirs(&ctx.data_dir, &ctx.swivox_dir);
    bind_runtime_plugin_dir(&ctx.plugin_dir);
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
            summary_zh: "Google Gemini 原生客户端与内置 Code Mode 多账号 OAuth、独立 5h/7d 额度监控、原生加密会话热切、ProxyBridge 免 TUN 按进程透明代理、禁止开机自启守护、MCP（Stdio + HTTP/SSE 桥接）与 Skills 管理。",
            summary_en: "Google Gemini native client & built-in Code Mode multi-account OAuth, independent 5h/7d quota, encrypted session hot-switching, ProxyBridge no-TUN process proxy, autostart blocker, MCP (Stdio + HTTP/SSE bridge) & Skills.",
            capabilities_zh: &[
                "Gemini 原生 OAuth PKCE 多账号",
                "Gemini 独立 5h / 7d 额度监控",
                "原生加密凭据热切与 ~/.gemini 同步",
                "ProxyBridge 免 TUN 按进程代理",
                "禁止 Gemini 开机自启动守护",
                "内置 MCP 挂载与 HTTP/SSE 协议桥接",
                "~/.gemini/config/skills 管理",
            ],
            capabilities_en: &[
                "Native Gemini OAuth PKCE Accounts",
                "Independent 5h / 7d Gemini Quota",
                "Encrypted Session Hot-Switch & ~/.gemini Sync",
                "ProxyBridge No-TUN Process Proxy",
                "Gemini Login Autostart Blocker",
                "Bundled MCP & HTTP/SSE Protocol Bridge",
                "~/.gemini/config/skills Manager",
            ],
            supported_platforms: &["macOS", "Windows", "Linux"],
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
        let live_logged_in = live_app_has_authenticated_session();
        let live_owner_id = live_logged_in
            .then(|| live_session_owner_account_id(&state))
            .flatten();
        let live_owner_email = live_owner_id.as_deref().and_then(|oid| {
            state
                .accounts
                .iter()
                .find(|a| a.id == oid)
                .map(|a| a.email.clone())
        });
        let live_mismatch_other = match (active_acc, live_owner_id.as_deref()) {
            (Some(acc), Some(oid)) if acc.id != oid => live_owner_email.clone(),
            _ => None,
        };
        let live_unknown_external =
            live_logged_in && live_owner_id.is_none() && read_live_gemini_app_gaia_id().is_some();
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
                } else if let Some(ref other_email) = live_mismatch_other {
                    let target_email = active_acc.map(|a| a.email.as_str()).unwrap_or("");
                    if active_session_bound {
                        format!(
                            "已配置 {} 个账号 · 客户端当前停留在「{other_email}」，点击「切换并重启」可即时切至「{target_email}」",
                            state.accounts.len()
                        )
                    } else {
                        format!(
                            "检测到 Gemini.app 当前实际登录为「{other_email}」，与选中账号「{target_email}」不一致 · 请对「{target_email}」点「切换并重启」并在浏览器选择「{target_email}」完成绑定"
                        )
                    }
                } else if live_unknown_external && !active_session_bound {
                    let target_email = active_acc.map(|a| a.email.as_str()).unwrap_or("");
                    format!(
                        "检测到 Gemini.app 登录的 Google 账号不在当前列表中，与选中账号「{target_email}」不一致 · 请点「切换并重启」改登「{target_email}」"
                    )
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
                status: if state.accounts.is_empty()
                    || !active_session_bound
                    || (live_mismatch_other.is_some() && !active_session_bound)
                    || (live_unknown_external && !active_session_bound)
                {
                    "warn".to_string()
                } else {
                    "ok".to_string()
                },
            },
            {
                let pb = inspect_proxy_bridge_status();
                let (detail, status) = if pb.managed_running {
                    let px = pb
                        .active_proxy_display
                        .as_deref()
                        .unwrap_or("configured proxy");
                    if pb.awaiting_approval {
                        (
                            format!(
                                "等待系统扩展授权（{px}）· 请在「系统设置 → 通用 → 登录项与扩展 → 网络扩展」开启 ProxyBridge 开关"
                            ),
                            "warn".to_string(),
                        )
                    } else {
                        (
                            format!("免 TUN 按进程透明代理运行中 -> {px}（仅接管 Gemini 客户端）"),
                            "running".to_string(),
                        )
                    }
                } else if pb.installed {
                    let ver = pb
                        .version
                        .as_deref()
                        .map(|v| format!(" v{v}"))
                        .unwrap_or_default();
                    let origin = if pb.bundled {
                        "已内置免外挂 ProxyBridge"
                    } else if cfg!(target_os = "macos") {
                        "已安装公证版 ProxyBridge"
                    } else {
                        "已安装 ProxyBridge"
                    };
                    if state.proxy_bridge_mode.eq_ignore_ascii_case("disabled") {
                        (
                            format!("{origin}{ver}（自动联动已关闭）"),
                            "found".to_string(),
                        )
                    } else if pb.gui_running {
                        (
                            format!("{origin}{ver} · 检测到 GUI 窗口运行中，退出 GUI 后可由 Swivox 自动托管"),
                            "warn".to_string(),
                        )
                    } else {
                        (
                            format!("{origin}{ver} · 启动/切号时将自动免 TUN 接管 Gemini 流量"),
                            "ready".to_string(),
                        )
                    }
                } else {
                    (
                        "未安装开源 ProxyBridge · 请前往「Gemini 增强」一键下载安装 ProxyBridge（免 TUN）或开启系统 TUN"
                            .to_string(),
                        "warn".to_string(),
                    )
                };
                HealthCardItem {
                    id: "gemini-proxy-bridge".to_string(),
                    title_zh: "免 TUN 透明代理（ProxyBridge）".to_string(),
                    title_en: "No-TUN Transparent Proxy (ProxyBridge)".to_string(),
                    detail,
                    status,
                }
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
        // 卸载插件时始终先优雅停止 Swivox 托管的 ProxyBridge 进程，避免残留后台隧道
        let _ = stop_managed_proxy_bridge();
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
        purge_proxy_bridge_artifacts();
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
            let proxy_spec = crate::accounts::resolve_account_explicit_proxy(Some(acc))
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
    live_owner_id: Option<&str>,
) -> StandardAccountItem {
    let is_native = acc.is_native_gemini_oauth();
    let session_bound = account_has_bound_app_session(&acc.id, Some(state));
    let is_live_client_account = live_owner_id == Some(acc.id.as_str());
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
    let can_direct_inject = is_native
        && extract_jwt_sub(acc.token.id_token.as_deref()).is_some()
        && !acc.token.refresh_token.trim().is_empty()
        && gemini_safe_storage_available_silent();
    if is_live_client_account && session_bound {
        extra_meta.push("Gemini.app 当前登录（已绑定 · 免登录热切）".to_string());
    } else if session_bound {
        extra_meta.push("Gemini.app 会话：已绑定（免登录热切）".to_string());
    } else if can_direct_inject {
        extra_meta.push("Gemini.app 切换：支持一键钥匙串直写热切".to_string());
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

/// 将 Gemini 代理配置与 ProxyBridge 实际运行态合成诚实的「当前生效代理」描述，
/// 杜绝未安装 ProxyBridge 时误报「当前生效免 TUN 代理: http://...」导致用户困惑。
pub fn format_effective_gemini_target_proxy(
    eff_proxy: &str,
    pb: &ProxyBridgeStatus,
    auto_enabled: bool,
) -> String {
    let trimmed = eff_proxy.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("direct")
        || trimmed.eq_ignore_ascii_case("system (direct)")
    {
        return "直连 (direct)".to_string();
    }
    let safe_proxy = redact_proxy_url_for_display(trimmed);
    if pb.managed_running {
        let active_px = pb
            .active_proxy_display
            .as_deref()
            .map(redact_proxy_url_for_display)
            .unwrap_or_else(|| safe_proxy.clone());
        if pb.awaiting_approval {
            return format!("{active_px}（ProxyBridge 等待系统设置授权）");
        }
        return if pb.bundled {
            format!("内置 ProxyBridge 免 TUN 接管中 -> {active_px}")
        } else {
            format!("ProxyBridge 免 TUN 接管中 -> {active_px}")
        };
    }
    if pb.installed {
        if auto_enabled {
            if pb.bundled {
                format!("{safe_proxy}（内置 ProxyBridge 就绪，启动/切号自动接管）")
            } else {
                format!("{safe_proxy}（ProxyBridge 就绪，启动/切号自动接管）")
            }
        } else if pb.bundled {
            format!("{safe_proxy}（内置 ProxyBridge 自动联动已关，仅环境变量）")
        } else {
            format!("{safe_proxy}（ProxyBridge 自动联动已关，仅环境变量）")
        }
    } else {
        format!("{safe_proxy}（未装 ProxyBridge：仅环境变量，登录需一键安装或开 TUN）")
    }
}

pub fn build_standard_gemini_accounts_snapshot() -> StandardAccountsSnapshot {
    capture_live_gemini_app_session_now(false);
    let state = load_gemini_state();
    let active_acc = state
        .active_account_id
        .as_deref()
        .and_then(|id| state.accounts.iter().find(|a| a.id == id))
        .or_else(|| state.accounts.first());
    let eff_proxy = effective_proxy_for_gemini_account(active_acc, &state)
        .ok()
        .flatten()
        .unwrap_or_else(|| "system (direct)".to_string());
    let pb = inspect_proxy_bridge_status();
    let auto_enabled = !state.proxy_bridge_mode.eq_ignore_ascii_case("disabled");

    let mut effective_proxy_by_target = BTreeMap::new();
    effective_proxy_by_target.insert(
        "main".to_string(),
        format_effective_gemini_target_proxy(&eff_proxy, &pb, auto_enabled),
    );

    let mut custom_paths_by_target = BTreeMap::new();
    custom_paths_by_target.insert("main".to_string(), state.custom_app_path.clone());

    let live_owner_id = live_app_has_authenticated_session()
        .then(|| live_session_owner_account_id(&state))
        .flatten();
    let accounts = state
        .accounts
        .iter()
        .map(|acc| map_gemini_account_to_standard(acc, &state, live_owner_id.as_deref()))
        .collect();

    let custom_cards = vec![
        build_gemini_proxy_bridge_custom_card(&state, &eff_proxy, &pb, live_owner_id.as_deref()),
        build_gemini_autostart_guard_custom_card(&state),
    ];

    StandardAccountsSnapshot {
        active_account_id: state.active_account_id.clone(),
        accounts,
        launch_proxy_mode: state.launch_proxy_mode,
        launch_proxy_url: state.launch_proxy_url,
        effective_proxy_by_target,
        custom_paths_by_target,
        custom_cards,
    }
}

fn build_gemini_proxy_bridge_custom_card(
    state: &GeminiPluginState,
    eff_proxy: &str,
    pb: &ProxyBridgeStatus,
    live_owner_id: Option<&str>,
) -> StandardCustomCard {
    let install = discover_gemini_installation(Some(&state.custom_app_path));
    let target_pattern = if cfg!(target_os = "macos") {
        build_macos_gemini_process_pattern(install.bundle_path.as_deref())
    } else {
        build_win_linux_gemini_process_pattern(
            install.executable_path.as_deref(),
            cfg!(target_os = "windows"),
        )
    };
    let auto_enabled = !state.proxy_bridge_mode.eq_ignore_ascii_case("disabled");
    let has_proxy = !eff_proxy.eq_ignore_ascii_case("system (direct)")
        && !eff_proxy.eq_ignore_ascii_case("direct");
    let active_acc = state
        .active_account_id
        .as_deref()
        .and_then(|id| state.accounts.iter().find(|a| a.id == id))
        .or_else(|| state.accounts.first());
    let active_session_bound = active_acc
        .is_some_and(|acc| account_has_bound_app_session(&acc.id, Some(state)));
    let live_logged_in = live_app_has_authenticated_session();
    let live_owner_email = live_owner_id.and_then(|oid| {
        state
            .accounts
            .iter()
            .find(|a| a.id == oid)
            .map(|a| a.email.clone())
    });
    let live_is_different_account = match (active_acc, live_owner_id) {
        (Some(acc), Some(oid)) => acc.id != oid,
        (Some(_), None) => live_logged_in && read_live_gemini_app_gaia_id().is_some(),
        _ => false,
    };

    let mut badges = Vec::new();
    let mut badges_en = Vec::new();
    if pb.managed_running {
        if pb.awaiting_approval {
            badges.push(("待系统扩展授权".to_string(), "warn".to_string()));
            badges_en.push(("Awaiting Extension Approval".to_string(), "warn".to_string()));
        } else {
            badges.push(("免 TUN 接管中".to_string(), "good".to_string()));
            badges_en.push(("No-TUN Active".to_string(), "good".to_string()));
        }
    } else if pb.installed {
        let (ver_zh, ver_en) = if pb.bundled {
            (
                pb.version
                    .as_deref()
                    .map(|v| format!("内置 ProxyBridge v{v}"))
                    .unwrap_or_else(|| "内置免外挂引擎就绪".to_string()),
                pb.version
                    .as_deref()
                    .map(|v| format!("Bundled ProxyBridge v{v}"))
                    .unwrap_or_else(|| "Bundled Engine Ready".to_string()),
            )
        } else {
            (
                pb.version
                    .as_deref()
                    .map(|v| format!("ProxyBridge v{v}"))
                    .unwrap_or_else(|| "引擎已就绪".to_string()),
                pb.version
                    .as_deref()
                    .map(|v| format!("ProxyBridge v{v}"))
                    .unwrap_or_else(|| "Engine Ready".to_string()),
            )
        };
        badges.push((ver_zh, "info".to_string()));
        badges_en.push((ver_en, "info".to_string()));
    } else {
        badges.push(("需安装 ProxyBridge".to_string(), "warn".to_string()));
        badges_en.push(("ProxyBridge Required".to_string(), "warn".to_string()));
    }

    if active_session_bound {
        badges.push(("客户端会话已绑定".to_string(), "good".to_string()));
        badges_en.push(("Client Session Bound".to_string(), "good".to_string()));
    } else if active_acc.is_some() {
        badges.push(("待客户端首次登录".to_string(), "warn".to_string()));
        badges_en.push(("Initial Sign-In Pending".to_string(), "warn".to_string()));
    }

    if pb.gui_running {
        badges.push(("GUI 运行中".to_string(), "warn".to_string()));
        badges_en.push(("GUI Running".to_string(), "warn".to_string()));
    }

    let proxy_env_diag = diagnose_gemini_proxy_environment(Some(eff_proxy));
    if let Some(ref diag) = proxy_env_diag {
        if diag.is_blocking {
            badges.push(("代理异常/端口冲突".to_string(), "bad".to_string()));
            badges_en.push(("Proxy Unreachable / Conflict".to_string(), "bad".to_string()));
        } else {
            badges.push(("系统代理端口不一致".to_string(), "warn".to_string()));
            badges_en.push(("System Proxy Mismatch".to_string(), "warn".to_string()));
        }
    }

    let step1_val = if has_proxy {
        format!("✓ {}", redact_proxy_url_for_display(eff_proxy))
    } else {
        "未分配（直连）· 如网络无法直连 Google，请在下方为 Gemini 选择代理节点".to_string()
    };

    let step2_val = if pb.managed_running {
        let active_px = pb
            .active_proxy_display
            .as_deref()
            .map(redact_proxy_url_for_display)
            .unwrap_or_else(|| redact_proxy_url_for_display(eff_proxy));
        if pb.awaiting_approval {
            format!(
                "⏳ 等待授权（PID {} -> {active_px}）· 点「打开系统设置授权」→ 通用 → 登录项与扩展 → 网络扩展 → 开启 ProxyBridge",
                pb.managed_pid.unwrap_or(0)
            )
        } else if cfg!(target_os = "macos") {
            format!(
                "✓ 运行中（PID {} -> {active_px} · DNS 防污染：{}）",
                pb.managed_pid.unwrap_or(0),
                if state.proxy_bridge_dns_enabled {
                    "开"
                } else {
                    "关"
                }
            )
        } else {
            format!("✓ 运行中（PID {} -> {active_px}）", pb.managed_pid.unwrap_or(0))
        }
    } else if pb.installed {
        let ver = pb
            .version
            .as_deref()
            .map(|v| format!("v{v} · "))
            .unwrap_or_default();
        if pb.bundled {
            if auto_enabled {
                format!("✓ 插件已内置免外挂引擎（{ver}启动或切号时自动免 TUN 接管，也可立即开启）")
            } else {
                format!("插件已内置免外挂引擎（{ver}自动联动已关闭）")
            }
        } else if cfg!(target_os = "macos") {
            if auto_enabled {
                format!("✓ 已安装公证版 ProxyBridge.app（{ver}零冲突 · 启动或切号时自动免 TUN 接管，也可立即开启）")
            } else {
                format!("已安装公证版 ProxyBridge.app（{ver}自动联动已关闭）")
            }
        } else if auto_enabled {
            format!("✓ 已安装（{ver}启动或切号时自动免 TUN 接管，也可立即开启）")
        } else {
            format!("已安装（{ver}自动联动已关闭）")
        }
    } else if let Some(ref cached) = pb.cached_installer_path {
        let fname = Path::new(cached)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("installer");
        format!("已下载待安装（{fname}）· 点击下方「打开已下载安装器」完成安装")
    } else {
        "未安装 · 点击下方「一键下载安装 ProxyBridge」自动校验并启动官方安装向导".to_string()
    };

    let step3_val = match active_acc {
        None => "尚未在「账号与配额」添加 Gemini 账号".to_string(),
        Some(acc) if active_session_bound => {
            if live_owner_id == Some(acc.id.as_str()) {
                format!("✓ 已绑定且客户端当前正登录「{}」（后续多号切换免登录直达）", acc.email)
            } else if let Some(ref other_email) = live_owner_email {
                format!(
                    "✓ 已绑定「{}」（客户端当前仍登录「{other_email}」，点击「切换并重启」立即切换）",
                    acc.email
                )
            } else {
                format!("✓ 已绑定「{}」（后续启动与多号切换免登录直达）", acc.email)
            }
        }
        Some(acc) if live_logged_in && live_is_different_account => {
            if let Some(ref other_email) = live_owner_email {
                format!(
                    "⚠ 客户端实际登录的是「{other_email}」（已自动归档），非当前选中「{}」· 点「重启并登录绑定」并在浏览器选择「{}」",
                    acc.email, acc.email
                )
            } else {
                format!(
                    "⚠ 客户端登录的 Google 账号不在当前账号列表中 · 请添加该账号或点「重启并登录绑定」改登「{}」",
                    acc.email
                )
            }
        }
        Some(acc) if live_logged_in => {
            format!(
                "检测到 Gemini.app 已登录 · 等待校验身份或点「同步客户端登录态」归档绑定至「{}」",
                acc.email
            )
        }
        Some(acc) => {
            if acc.is_native_gemini_oauth()
                && extract_jwt_sub(acc.token.id_token.as_deref()).is_some()
                && gemini_safe_storage_available_silent()
            {
                format!(
                    "就绪：点「切换并重启」或「启动 Gemini.app」将自动通过本机钥匙串直写「{}」加密凭据（首次弹窗点「始终允许」即可免登录直达）",
                    acc.email
                )
            } else {
                format!(
                    "待首次登录绑定「{}」· 代理就绪后点「启动 Gemini.app 并登录绑定」，在浏览器选择「{}」登录",
                    acc.email, acc.email
                )
            }
        }
    };

    let step1_val_en = if has_proxy {
        format!("✓ {}", redact_proxy_url_for_display(eff_proxy))
    } else {
        "Unassigned (Direct) · Select an upstream proxy node below if Google is blocked".to_string()
    };
    let step2_val_en = if pb.managed_running {
        let active_px = pb
            .active_proxy_display
            .as_deref()
            .map(redact_proxy_url_for_display)
            .unwrap_or_else(|| redact_proxy_url_for_display(eff_proxy));
        if pb.awaiting_approval {
            format!(
                "⏳ Awaiting approval (PID {} -> {active_px}) · Enable ProxyBridge in System Settings -> Login Items & Extensions -> Network Extensions",
                pb.managed_pid.unwrap_or(0)
            )
        } else if cfg!(target_os = "macos") {
            format!(
                "✓ Running (PID {} -> {active_px} · DNS Proxy: {})",
                pb.managed_pid.unwrap_or(0),
                if state.proxy_bridge_dns_enabled {
                    "On"
                } else {
                    "Off"
                }
            )
        } else {
            format!("✓ Running (PID {} -> {active_px})", pb.managed_pid.unwrap_or(0))
        }
    } else if pb.installed {
        let ver = pb
            .version
            .as_deref()
            .map(|v| format!("v{v} · "))
            .unwrap_or_default();
        if auto_enabled {
            format!("✓ Ready ({ver}auto-starts on Gemini launch or account switch)")
        } else {
            format!("Installed ({ver}auto-link disabled)")
        }
    } else if let Some(ref cached) = pb.cached_installer_path {
        let fname = Path::new(cached)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("installer");
        format!("Downloaded ({fname}) · Click 'Open Downloaded Installer' below")
    } else {
        "Not installed · Click 'Download & Install ProxyBridge' below".to_string()
    };
    let step3_val_en = match active_acc {
        None => "No Gemini account added in Accounts & Quota yet".to_string(),
        Some(acc) if active_session_bound => {
            if live_owner_id == Some(acc.id.as_str()) {
                format!("✓ Bound & currently signed into {} (1-click switching ready)", acc.email)
            } else if let Some(ref other_email) = live_owner_email {
                format!(
                    "✓ Bound to {} (client currently signed into {other_email}; click Switch & Restart to apply)",
                    acc.email
                )
            } else {
                format!("✓ Bound to {} (1-click sign-in-free switching ready)", acc.email)
            }
        }
        Some(acc) if live_logged_in && live_is_different_account => {
            if let Some(ref other_email) = live_owner_email {
                format!(
                    "⚠ Client is signed into {other_email} (archived), not {} · Click Launch to Sign In and select {}",
                    acc.email, acc.email
                )
            } else {
                format!(
                    "⚠ Client is signed into an unlisted Google account · Add it or click Launch to Sign In as {}",
                    acc.email
                )
            }
        }
        Some(acc) if live_logged_in => {
            format!("Client signed in · Click Sync Client Session to bind to {}", acc.email)
        }
        Some(acc) => {
            format!("Ready to bind {} on next launch / switch", acc.email)
        }
    };

    let mut info_rows = vec![
        ("① 上游代理节点".to_string(), step1_val),
        ("② 免 TUN 代理引擎".to_string(), step2_val),
        ("③ 客户端登录会话".to_string(), step3_val),
        (
            "底层引擎与定向规则".to_string(),
            format!("{} · 仅接管 {}", current_platform_engine_label(), target_pattern),
        ),
    ];
    let mut info_rows_en = vec![
        ("1. Upstream Proxy".to_string(), step1_val_en),
        ("2. No-TUN Engine".to_string(), step2_val_en),
        ("3. Client Session".to_string(), step3_val_en),
        (
            "Engine & Process Rule".to_string(),
            format!(
                "{} · Scoped to {}",
                current_platform_engine_label_en(),
                target_pattern
            ),
        ),
    ];

    if let Some(ref diag) = proxy_env_diag {
        info_rows.push(("代理环境诊断".to_string(), format!("⚠ {}", diag.warning_zh)));
        info_rows_en.push(("Proxy Diagnostic".to_string(), format!("⚠ {}", diag.warning_en)));
    }

    if let Some(ref err) = pb.last_error {
        info_rows.push(("最近异常".to_string(), err.clone()));
        info_rows_en.push(("Last Error".to_string(), err.clone()));
    } else if let Some(ref line) = pb.last_log_line
        && pb.managed_running
    {
        info_rows.push(("引擎日志".to_string(), line.clone()));
        info_rows_en.push(("Engine Log".to_string(), line.clone()));
    }

    let mut actions = Vec::new();
    let push_act = |list: &mut Vec<StandardCustomActionSpec>,
                    id: &str,
                    zh: &str,
                    en: &str,
                    variant: &str| {
        list.push(StandardCustomActionSpec {
            action_id: id.to_string(),
            label_zh: zh.to_string(),
            label_en: en.to_string(),
            variant: variant.to_string(),
            confirm_title_zh: None,
            confirm_title_en: None,
            confirm_body_zh: None,
            confirm_body_en: None,
        });
    };

    if !pb.installed {
        if pb.cached_installer_path.is_some() {
            push_act(
                &mut actions,
                "install_proxy_bridge",
                "打开已下载安装器",
                "Open Downloaded Installer",
                "primary",
            );
        } else {
            push_act(
                &mut actions,
                "install_proxy_bridge",
                "一键下载安装 ProxyBridge",
                "Download & Install ProxyBridge",
                "primary",
            );
        }
        push_act(
            &mut actions,
            "sync_gemini_session",
            "重新检测状态",
            "Re-check Status",
            "outline",
        );
        push_act(
            &mut actions,
            "probe_oauth_connectivity",
            "检测连通性",
            "Test Connectivity",
            "outline",
        );
        push_act(
            &mut actions,
            "open_proxy_bridge_releases",
            "手动下载页",
            "Manual Releases Page",
            "outline",
        );
    } else if pb.managed_running && pb.awaiting_approval {
        if cfg!(target_os = "macos") {
            push_act(
                &mut actions,
                "open_macos_extension_settings",
                "打开系统设置授权",
                "Open System Settings",
                "primary",
            );
        }
        push_act(
            &mut actions,
            "sync_gemini_session",
            "刷新授权状态",
            "Refresh Approval",
            "secondary",
        );
        push_act(
            &mut actions,
            "stop_proxy_bridge",
            "停止透明代理",
            "Stop Proxy",
            "danger",
        );
    } else if pb.managed_running {
        if active_acc.is_some() && !active_session_bound {
            if live_logged_in && !live_is_different_account {
                push_act(
                    &mut actions,
                    "sync_gemini_session",
                    "同步客户端登录态",
                    "Sync Client Session",
                    "primary",
                );
            } else {
                push_act(
                    &mut actions,
                    "launch_for_session_binding",
                    if live_is_different_account {
                        "重启并登录绑定"
                    } else {
                        "启动 Gemini.app 并登录绑定"
                    },
                    "Launch Gemini.app to Sign In",
                    "primary",
                );
                push_act(
                    &mut actions,
                    "sync_gemini_session",
                    "同步登录态",
                    "Sync Session",
                    "secondary",
                );
            }
        } else {
            push_act(
                &mut actions,
                "restart_proxy_bridge",
                "重载代理规则",
                "Reload Proxy Rules",
                "secondary",
            );
        }
        push_act(
            &mut actions,
            "stop_proxy_bridge",
            "停止透明代理",
            "Stop Proxy",
            "danger",
        );
        if cfg!(target_os = "macos") {
            push_act(
                &mut actions,
                "toggle_proxy_bridge_dns",
                if state.proxy_bridge_dns_enabled {
                    "DNS 防污染：开"
                } else {
                    "DNS 防污染：关"
                },
                if state.proxy_bridge_dns_enabled {
                    "DNS Proxy: On"
                } else {
                    "DNS Proxy: Off"
                },
                "outline",
            );
        }
        if active_session_bound {
            actions.push(StandardCustomActionSpec {
                action_id: "reset_gemini_session_vault".to_string(),
                label_zh: "重置客户端会话绑定".to_string(),
                label_en: "Reset Client Session Binding".to_string(),
                variant: "outline".to_string(),
                confirm_title_zh: Some("重置当前账号的 Gemini.app 会话绑定？".to_string()),
                confirm_title_en: Some("Reset Gemini.app session binding for active account?".to_string()),
                confirm_body_zh: Some(
                    "将停止运行中的 Gemini.app 并清空当前激活账号的本地加密会话快照（不影响 Swivox OAuth 额度监控），下次启动需在 Gemini.app 内重新点击一次「登录」完成绑定。"
                        .to_string(),
                ),
                confirm_body_en: Some(
                    "Stops Gemini.app and clears the bound client session snapshot for the active account. You can sign in again in Gemini.app to rebind."
                        .to_string(),
                ),
            });
        }
    } else {
        if pb.gui_running {
            push_act(
                &mut actions,
                "quit_proxy_bridge_gui",
                "退出 ProxyBridge GUI",
                "Quit ProxyBridge GUI",
                "outline",
            );
        }
        push_act(
            &mut actions,
            "start_proxy_bridge",
            "启动免 TUN 透明代理",
            "Start No-TUN Proxy",
            "primary",
        );
        if active_acc.is_some()
            && !active_session_bound
            && live_logged_in
            && !live_is_different_account
        {
            push_act(
                &mut actions,
                "sync_gemini_session",
                "同步客户端登录态",
                "Sync Client Session",
                "secondary",
            );
        }
        push_act(
            &mut actions,
            "toggle_proxy_bridge_auto",
            if auto_enabled {
                "随启动联动：开"
            } else {
                "随启动联动：关"
            },
            if auto_enabled {
                "Auto-Link: On"
            } else {
                "Auto-Link: Off"
            },
            "outline",
        );
        if cfg!(target_os = "macos") {
            push_act(
                &mut actions,
                "toggle_proxy_bridge_dns",
                if state.proxy_bridge_dns_enabled {
                    "DNS 防污染：开"
                } else {
                    "DNS 防污染：关"
                },
                if state.proxy_bridge_dns_enabled {
                    "DNS Proxy: On"
                } else {
                    "DNS Proxy: Off"
                },
                "outline",
            );
        }
        push_act(
            &mut actions,
            "probe_oauth_connectivity",
            "检测连通性",
            "Test Connectivity",
            "outline",
        );
    }

    StandardCustomCard {
        id: "gemini-proxy-bridge".to_string(),
        title_zh: "Gemini 一键接入向导与免 TUN 透明代理（ProxyBridge）".to_string(),
        title_en: "Gemini Setup Wizard & No-TUN Transparent Proxy (ProxyBridge)".to_string(),
        subtitle_zh: "官方 Gemini.app 内置 ArgoLib 会忽略代理环境变量。按下方 3 步完成免 TUN 代理与客户端首次登录绑定，后续切号与启动即可免登录直达。".to_string(),
        subtitle_en: "Official Gemini.app ignores proxy env vars (CURLOPT_NOPROXY=*). Complete the 3 steps below once for automatic no-TUN routing and 1-click account switching.".to_string(),
        badges,
        badges_en,
        info_rows,
        info_rows_en,
        actions,
    }
}

fn build_gemini_autostart_guard_custom_card(state: &GeminiPluginState) -> StandardCustomCard {
    let status = inspect_gemini_autostart_status(
        state.disable_gemini_autostart,
        Some(&state.custom_app_path),
    );
    let mut badges = Vec::new();
    let mut badges_en = Vec::new();
    if state.disable_gemini_autostart {
        if status.autostart_active {
            badges.push(("守护已开 · 待清理残留".to_string(), "warn".to_string()));
            badges_en.push(("Guard On · Pending Cleanup".to_string(), "warn".to_string()));
        } else {
            badges.push(("已禁止自启动".to_string(), "good".to_string()));
            badges_en.push(("Autostart Blocked".to_string(), "good".to_string()));
        }
    } else if status.autostart_active {
        badges.push(("系统自启动活跃".to_string(), "warn".to_string()));
        badges_en.push(("Autostart Active".to_string(), "warn".to_string()));
    } else {
        badges.push(("未开启守护".to_string(), "secondary".to_string()));
        badges_en.push(("Guard Disabled".to_string(), "secondary".to_string()));
    }
    if status.launcher_running {
        badges.push(("后台启动器运行中".to_string(), "info".to_string()));
        badges_en.push(("Launcher Running".to_string(), "info".to_string()));
    }

    let (login_item_desc, login_item_desc_en) = match status.system_login_item_status.as_deref() {
        Some(raw) => match raw.trim().to_ascii_uppercase().as_str() {
            "ENABLED" => (
                "已注册开机自启 (ENABLED)".to_string(),
                "Registered at login (ENABLED)".to_string(),
            ),
            "REQUIRES_APPROVAL" => (
                "待系统设置审批 (REQUIRES_APPROVAL)".to_string(),
                "Awaiting approval (REQUIRES_APPROVAL)".to_string(),
            ),
            "NOT_REGISTERED" => (
                "已注销 (NOT_REGISTERED)".to_string(),
                "Unregistered (NOT_REGISTERED)".to_string(),
            ),
            "NOT_FOUND" => (
                "未注册 (NOT_FOUND)".to_string(),
                "Not registered (NOT_FOUND)".to_string(),
            ),
            other => (other.to_string(), other.to_string()),
        },
        None => {
            if status.external_autostart_entries.is_empty() {
                (
                    "未检测到活跃开机启动项".to_string(),
                    "No active login startup entry detected".to_string(),
                )
            } else {
                let n = status.external_autostart_entries.len();
                (
                    format!("检测到 {n} 项外部自启动条目"),
                    format!("{n} external autostart entry(s) detected"),
                )
            }
        }
    };

    let (pref_desc, pref_desc_en) = match (
        status.pref_login_item_enabled,
        status.pref_pending_registration,
        status.pref_completed_initial_registration,
    ) {
        (Some(false), Some(false) | None, Some(true)) => (
            "✓ 已锁止（loginItemEnabled=false，禁止首次自动注册）".to_string(),
            "✓ Locked (loginItemEnabled=false, prevents automatic registration)".to_string(),
        ),
        (None, None, None) => {
            if cfg!(target_os = "macos") {
                (
                    "未初始化（开启后将写入防自动注册锁止偏好）".to_string(),
                    "Uninitialized (enabling writes anti-registration preference locks)"
                        .to_string(),
                )
            } else {
                (
                    "通过用户级系统启动项检测与清理生效".to_string(),
                    "Enforced via user-level startup entry detection and cleanup".to_string(),
                )
            }
        }
        (en, pend, init) => {
            let s = format!(
                "loginItemEnabled={} · pending={} · initialDone={}",
                en.map(|b| if b { "true" } else { "false" })
                    .unwrap_or("unset"),
                pend.map(|b| if b { "true" } else { "false" })
                    .unwrap_or("false"),
                init.map(|b| if b { "true" } else { "false" })
                    .unwrap_or("false"),
            );
            (s.clone(), s)
        }
    };

    let mut info_rows = vec![
        (
            "禁止自启动守护".to_string(),
            if state.disable_gemini_autostart {
                "✓ 已开启（启动 / 切号 / 停止客户端时自动锁止并拦截反弹注册）".to_string()
            } else {
                "未开启（允许 Gemini 客户端自行管理登录启动项）".to_string()
            },
        ),
        ("系统登录项状态".to_string(), login_item_desc),
        ("客户端自启偏好".to_string(), pref_desc),
        (
            "后台启动器进程".to_string(),
            if status.launcher_running {
                "运行中（GeminiAppLauncher 后台驻留进程）".to_string()
            } else {
                "未运行".to_string()
            },
        ),
    ];
    let mut info_rows_en = vec![
        (
            "Autostart Blocker Guard".to_string(),
            if state.disable_gemini_autostart {
                "✓ Enabled (locks preferences & blocks re-registration on launch / switch / stop)"
                    .to_string()
            } else {
                "Disabled (allows Gemini client to manage its own login startup item)".to_string()
            },
        ),
        ("System Login Item".to_string(), login_item_desc_en),
        ("Client Startup Prefs".to_string(), pref_desc_en),
        (
            "Background Launcher".to_string(),
            if status.launcher_running {
                "Running (GeminiAppLauncher background helper)".to_string()
            } else {
                "Not running".to_string()
            },
        ),
    ];
    if !status.external_autostart_entries.is_empty() {
        let joined = status.external_autostart_entries.join(" · ");
        info_rows.push(("外部自启动条目".to_string(), joined.clone()));
        info_rows_en.push(("External Startup Entries".to_string(), joined));
    }

    let actions = vec![
        StandardCustomActionSpec {
            action_id: "toggle_disable_gemini_autostart".to_string(),
            label_zh: if state.disable_gemini_autostart {
                "关闭禁止自启动".to_string()
            } else {
                "开启禁止自启动".to_string()
            },
            label_en: if state.disable_gemini_autostart {
                "Disable Autostart Block".to_string()
            } else {
                "Enable Autostart Block".to_string()
            },
            variant: if state.disable_gemini_autostart {
                "outline".to_string()
            } else {
                "primary".to_string()
            },
            confirm_title_zh: None,
            confirm_title_en: None,
            confirm_body_zh: None,
            confirm_body_en: None,
        },
        StandardCustomActionSpec {
            action_id: "enforce_disable_gemini_autostart".to_string(),
            label_zh: "立即清理并禁止".to_string(),
            label_en: "Clean & Block Now".to_string(),
            variant: "secondary".to_string(),
            confirm_title_zh: None,
            confirm_title_en: None,
            confirm_body_zh: None,
            confirm_body_en: None,
        },
    ];

    StandardCustomCard {
        id: "gemini-autostart-guard".to_string(),
        title_zh: "禁止 Gemini 开机自启动".to_string(),
        title_en: "Disable Gemini Autostart".to_string(),
        subtitle_zh: "无需修改安装包签名，通过原生登录项注销通知、共享偏好锁止与用户级自启动目录清理，彻底阻止 Gemini 及其后台启动器在系统登录时自动拉起。".to_string(),
        subtitle_en: "Blocks Gemini and its background launcher from auto-starting at login without altering signed app bundles, combining native login-item unregistration, preference locking, and user autostart cleanup.".to_string(),
        badges,
        badges_en,
        info_rows,
        info_rows_en,
        actions,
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
                synced_tool_count: s.synced_tool_count,
                status_badge_zh: s.status_badge_zh,
                status_badge_en: s.status_badge_en,
                status_tone: s.status_tone,
                warning_zh: s.warning_zh,
                warning_en: s.warning_en,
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
        supports_schema_sync: true,
        client_running: snap.client_running,
        banner_tip_zh: Some(
            "生效提示：① 客户端仅在启动时加载已同步的工具元数据，新增或修改 MCP 后请确认服务已启动，点击右上角「同步并重启生效」并新建对话（旧对话标签页不会热挂载新工具）；② Stdio 与 HTTP / SSE 服务均受支持（插件会自动为 HTTP / SSE 服务配置协议桥接并保持 mcp_config.json 标准格式兼容 Code Mode），重启后在输入框输入 @ 即可唤出工具提及菜单或直接让模型调用。"
                .to_string(),
        ),
        banner_tip_en: Some(
            "Notes: (1) The client loads synced tool schemas at startup — ensure your MCP server is running, click 'Sync & Restart Client', and open a new chat tab; (2) Both Stdio and HTTP / SSE servers are supported (HTTP / SSE endpoints are automatically bridged while keeping mcp_config.json compatible with Code Mode), and typing '@' in a new chat opens the tool mention picker."
                .to_string(),
        ),
        last_sync_note_zh: snap.last_sync_note_zh,
        last_sync_note_en: snap.last_sync_note_en,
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
        ..Default::default()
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

fn gemini_lifecycle_op_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn is_mutating_lifecycle_rpc(method: &str, params: &Value) -> bool {
    match method {
        "host.launch"
        | "host.stop"
        | "lifecycle.purge_data"
        | "accounts.switch"
        | "enhance.save_settings" => true,
        "mcp.sync_tools" => params
            .get("restartClient")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        "custom.invoke" => matches!(
            params.get("actionId").and_then(Value::as_str).unwrap_or(""),
            "launch_for_session_binding"
                | "reset_gemini_session_vault"
                | "start_proxy_bridge"
                | "restart_proxy_bridge"
                | "stop_proxy_bridge"
                | "sync_proxy_bridge_slot"
                | "toggle_proxy_bridge_auto"
                | "toggle_proxy_bridge_dns"
                | "toggle_disable_gemini_autostart"
                | "enforce_disable_gemini_autostart"
        ),
        _ => false,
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
        let _op_guard = if is_mutating_lifecycle_rpc(method, &params) {
            Some(gemini_lifecycle_op_lock().lock().await)
        } else {
            None
        };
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
                let st_after = load_gemini_state();
                let has_accounts = !st_after.accounts.is_empty();
                let active_email_hint = st_after
                    .active_account_id
                    .as_deref()
                    .and_then(|id| st_after.accounts.iter().find(|a| a.id == id))
                    .or_else(|| st_after.accounts.first())
                    .map(|a| a.email.clone());
                let proxy_desc = out
                    .proxy_applied
                    .as_deref()
                    .map(redact_proxy_url_for_display)
                    .unwrap_or_else(|| "system (direct)".to_string());
                let action_zh = if out.restarted { "已重启" } else { "已启动" };
                let action_en = if out.restarted { "Restarted" } else { "Launched" };
                let bridge_tail_zh = out
                    .proxy_bridge_note
                    .as_deref()
                    .map(|n| format!(" · {n}"))
                    .unwrap_or_default();
                let (msg_zh, msg_en) = if out.account_injected {
                    (
                        format!("{action_zh} Gemini.app（代理：{proxy_desc}，已恢复当前激活账号原生登录态{bridge_tail_zh}）。"),
                        format!("{action_en} Gemini.app (proxy: {proxy_desc}, restored native signed-in session)."),
                    )
                } else if has_accounts {
                    let choose_hint = active_email_hint
                        .as_deref()
                        .map(|e| format!("，并在浏览器中选择「{e}」"))
                        .unwrap_or_default();
                    (
                        format!(
                            "{action_zh} Gemini.app（代理：{proxy_desc}{bridge_tail_zh}）：该账号尚未绑定客户端加密会话，请在弹出的「登录 Gemini」窗口点击「登录」{choose_hint}，Swivox 将自动校验并绑定，后续启动与切号免登录直达。"
                        ),
                        format!(
                            "{action_en} Gemini.app (proxy: {proxy_desc}): click \"Sign in\" once in the Gemini window and select the matching Google account to bind its encrypted session."
                        ),
                    )
                } else {
                    (
                        format!("{action_zh} Gemini.app（代理：{proxy_desc}{bridge_tail_zh}）。"),
                        format!("{action_en} Gemini.app (proxy: {proxy_desc})."),
                    )
                };
                Ok(serde_json::to_value(StandardLaunchOutcome {
                    restarted: out.restarted,
                    proxy_applied: out
                        .proxy_applied
                        .as_deref()
                        .map(redact_proxy_url_for_display),
                    message_zh: msg_zh,
                    message_en: msg_en,
                })?)
            }
            "host.stop" => {
                let state_before = load_gemini_state();
                let custom_path = state_before.custom_app_path;
                let guard_autostart = state_before.disable_gemini_autostart;
                let (cnt, stopped_bridge) = tokio::task::spawn_blocking(move || {
                    let c = crate::process::stop_gemini_app(Some(&custom_path))?;
                    let b = stop_managed_proxy_bridge().unwrap_or(false);
                    if guard_autostart {
                        enforce_gemini_autostart_guard_if_enabled(true, Some(&custom_path), true);
                    }
                    Ok::<(usize, bool), anyhow::Error>((c, b))
                })
                .await??;
                capture_live_gemini_app_session_now(true);
                let (msg_zh, msg_en) = if cnt > 0 && stopped_bridge {
                    (
                        "已停止 Gemini.app 及内置辅助进程、归档当前登录会话，并同步关闭托管的 ProxyBridge 透明代理。".to_string(),
                        "Stopped Gemini.app, archived active session, and stopped managed ProxyBridge tunnel.".to_string(),
                    )
                } else if cnt > 0 {
                    (
                        "已停止 Gemini.app 及内置辅助进程，并归档当前登录会话。".to_string(),
                        "Stopped Gemini.app and archived active client session.".to_string(),
                    )
                } else if stopped_bridge {
                    (
                        "Gemini.app 未运行，已同步关闭托管的 ProxyBridge 透明代理。".to_string(),
                        "Gemini.app was not running; stopped managed ProxyBridge tunnel.".to_string(),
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
                purge_proxy_bridge_artifacts();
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
                tokio::task::spawn_blocking(move || {
                    crate::accounts::update_gemini_launch_settings(
                        custom_app_path,
                        proxy_mode,
                        proxy_url,
                    )
                })
                .await??;
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: "已保存 Gemini.app 启动路径与免 TUN 隔离代理设置。".to_string(),
                    message_en: "Saved Gemini.app launch path and proxy settings.".to_string(),
                    accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                    detect: Some(provider.detect_host_installation()),
                })?)
            }
            "custom.invoke" => {
                let action_id = params
                    .get("actionId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                match action_id {
                    "install_proxy_bridge" => {
                        let state = load_gemini_state();
                        let active_acc = state
                            .active_account_id
                            .as_deref()
                            .and_then(|id| state.accounts.iter().find(|a| a.id == id));
                        let dl_proxy =
                            effective_proxy_for_gemini_account(active_acc, &state).ok().flatten();
                        let res =
                            download_and_launch_proxy_bridge_installer(dl_proxy.as_deref()).await?;
                        let verify_tag = if res.sha256_verified {
                            "SHA-256 校验通过"
                        } else {
                            "下载完成"
                        };
                        let cache_tag = if res.reused_cache {
                            "已复用本地校验缓存"
                        } else {
                            verify_tag
                        };
                        let (msg_zh, msg_en) = if let Some(ref bin_path) = res.installed_binary_path
                        {
                            (
                                format!(
                                    "已自动安装 ProxyBridge {}（{cache_tag}）至 {bin_path}，现在可点击「启动免 TUN 透明代理」。",
                                    res.tag_name
                                ),
                                format!(
                                    "Installed ProxyBridge {} to {bin_path}. You can now start No-TUN proxy.",
                                    res.tag_name
                                ),
                            )
                        } else if cfg!(target_os = "macos") {
                            (
                                format!(
                                    "已下载官方公证包 {}（{cache_tag}）并打开 macOS 安装器。完成安装后 Swivox 将自动识别，随后点击「启动免 TUN 透明代理」即可。",
                                    res.asset_name
                                ),
                                format!(
                                    "Downloaded {} and opened macOS Installer. Finish installing and Swivox will auto-detect it.",
                                    res.asset_name
                                ),
                            )
                        } else {
                            (
                                format!(
                                    "已下载 {}（{cache_tag}）并拉起官方安装向导，完成安装后 Swivox 将自动识别。",
                                    res.asset_name
                                ),
                                format!(
                                    "Downloaded {} and launched installer. Swivox will detect it once installation completes.",
                                    res.asset_name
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
                    "open_macos_extension_settings" => {
                        open_macos_system_extension_settings()?;
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: "已打开 macOS「系统设置 → 通用 → 登录项与扩展」：请滑到下方「网络扩展」点右侧 (i) 图标，开启 ProxyBridge 开关并在系统弹窗点「允许」。".to_string(),
                            message_en: "Opened macOS Login Items & Extensions: click (i) next to Network Extensions, enable ProxyBridge, and click Allow.".to_string(),
                            accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                            detect: Some(provider.detect_host_installation()),
                        })?)
                    }
                    "sync_gemini_session" => {
                        let report =
                            tokio::task::spawn_blocking(sync_or_capture_live_gemini_session_detailed)
                                .await?;
                        let pb = inspect_proxy_bridge_status();
                        let (msg_zh, msg_en) = if report.active_account_bound
                            && (report.live_owner_matches_active || !report.live_authenticated)
                        {
                            let email = report.active_account_email.as_deref().unwrap_or("");
                            (
                                format!(
                                    "已同步状态：客户端会话已绑定至「{email}」，后续启动与多账号切换免登录直达。"
                                ),
                                format!("Synced: Gemini.app session bound to {email}."),
                            )
                        } else if let Some(ref live_email) = report.live_owner_email
                            && report.active_account_email.as_deref() != Some(live_email.as_str())
                        {
                            let target_email = report.active_account_email.as_deref().unwrap_or("");
                            (
                                format!(
                                    "已核验：Gemini.app 当前实际登录的是「{live_email}」（已自动归档至该账号），与当前选中账号「{target_email}」不一致。请对「{target_email}」点击「切换并重启」，并在浏览器中选择「{target_email}」完成绑定。"
                                ),
                                format!(
                                    "Verified: Gemini.app is currently signed into {live_email} (archived there), not {target_email}. Switch & Restart to bind {target_email}."
                                ),
                            )
                        } else if report.live_authenticated {
                            (
                                "检测到 Gemini.app 已登录，但该 Google 账号与 Swivox 已有账号的 GAIA 身份不匹配（已安全备份到 _unassigned）；请先添加对应账号或重新切换登录。".to_string(),
                                "Detected signed-in Gemini.app session for an unlisted Google account (backed up to _unassigned).".to_string(),
                            )
                        } else if pb.installed && pb.managed_running && !pb.awaiting_approval {
                            (
                                "ProxyBridge 免 TUN 代理运行正常，但 Gemini.app 尚未完成登录；请点击「启动 Gemini.app 并登录绑定」并在窗口完成一次登录。".to_string(),
                                "ProxyBridge is active, but Gemini.app is not signed in yet.".to_string(),
                            )
                        } else if pb.installed {
                            (
                                "已检测到 ProxyBridge 就绪；点击「启动免 TUN 透明代理」后即可登录并自动绑定 Gemini.app 会话。".to_string(),
                                "ProxyBridge detected and ready; start No-TUN proxy to sign in to Gemini.app.".to_string(),
                            )
                        } else {
                            (
                                "已刷新状态：当前尚未检测到 ProxyBridge 或 Gemini.app 已登录会话。".to_string(),
                                "Refreshed: ProxyBridge or signed-in Gemini.app session not detected yet.".to_string(),
                            )
                        };
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: msg_zh,
                            message_en: msg_en,
                            accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                            detect: Some(provider.detect_host_installation()),
                        })?)
                    }
                    "launch_for_session_binding" => {
                        let out = crate::accounts::launch_active_gemini_client(true).await?;
                        let st_after = load_gemini_state();
                        let active_email = st_after
                            .active_account_id
                            .as_deref()
                            .and_then(|id| st_after.accounts.iter().find(|a| a.id == id))
                            .or_else(|| st_after.accounts.first())
                            .map(|a| a.email.clone());
                        let proxy_desc = out
                            .proxy_applied
                            .as_deref()
                            .map(redact_proxy_url_for_display)
                            .unwrap_or_else(|| "system (direct)".to_string());
                        let bridge_tail = out
                            .proxy_bridge_note
                            .as_deref()
                            .map(|n| format!(" · {n}"))
                            .unwrap_or_default();
                        let (msg_zh, msg_en) = if out.account_injected {
                            (
                                format!(
                                    "已重启 Gemini.app 并恢复原生登录态（代理：{proxy_desc}{bridge_tail}）。"
                                ),
                                format!(
                                    "Restarted Gemini.app with restored session (proxy: {proxy_desc})."
                                ),
                            )
                        } else {
                            let choose_hint = active_email
                                .as_deref()
                                .map(|e| format!("，并在浏览器中务必选择「{e}」"))
                                .unwrap_or_default();
                            (
                                format!(
                                    "已清空旧号并重启 Gemini.app（代理：{proxy_desc}{bridge_tail}）。请在弹出的窗口点击「登录」{choose_hint}，完成授权后 Swivox 将自动校验并绑定会话。"
                                ),
                                format!(
                                    "Relaunched Gemini.app over no-TUN proxy ({proxy_desc}). Click Sign in once and pick the target Google account; Swivox will verify and capture the session."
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
                    "reset_gemini_session_vault" => {
                        let email = reset_active_account_session_vault().await?;
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: format!(
                                "已清空「{email}」的 Gemini.app 客户端会话绑定，下次启动可在客户端内重新登录绑定。"
                            ),
                            message_en: format!(
                                "Reset Gemini.app client session binding for {email}."
                            ),
                            accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                            detect: Some(provider.detect_host_installation()),
                        })?)
                    }
                    "sync_proxy_bridge_slot" => {
                        let res = tokio::task::spawn_blocking(|| {
                            sync_running_proxy_bridge_for_current_state(true)
                        })
                        .await??;
                        let (msg_zh, msg_en) = match res {
                            Some(ProxyBridgeStartOutcome::Running { redacted_proxy, .. }) => (
                                format!(
                                    "已将 Gemini 客户端代理同步至 {redacted_proxy} 并热重载 ProxyBridge。"
                                ),
                                format!("Synced Gemini proxy to {redacted_proxy} and reloaded ProxyBridge."),
                            ),
                            Some(ProxyBridgeStartOutcome::SkippedDirect) => (
                                "已切换为直连模式，并自动停止托管的 ProxyBridge 透明代理。".to_string(),
                                "Switched to direct mode and stopped managed ProxyBridge.".to_string(),
                            ),
                            _ => (
                                "已更新 Gemini 客户端代理槽位分配。".to_string(),
                                "Updated Gemini client proxy slot.".to_string(),
                            ),
                        };
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: msg_zh,
                            message_en: msg_en,
                            accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                            detect: Some(provider.detect_host_installation()),
                        })?)
                    }
                    "open_proxy_bridge_releases" => {
                        open_proxy_bridge_releases_in_browser()?;
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: format!(
                                "已在浏览器打开 ProxyBridge 官方下载页（{}）。",
                                current_platform_download_hint_zh()
                            ),
                            message_en: format!(
                                "Opened ProxyBridge official releases ({PROXY_BRIDGE_RELEASES_URL})."
                            ),
                            accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                            detect: Some(provider.detect_host_installation()),
                        })?)
                    }
                    "start_proxy_bridge" | "restart_proxy_bridge" => {
                        let force_restart = action_id == "restart_proxy_bridge";
                        let state = load_gemini_state();
                        let active_acc = state
                            .active_account_id
                            .as_deref()
                            .and_then(|id| state.accounts.iter().find(|a| a.id == id));
                        let eff_proxy = effective_proxy_for_gemini_account(active_acc, &state)?;
                        let install = discover_gemini_installation(Some(&state.custom_app_path));
                        let dns_enabled = state.proxy_bridge_dns_enabled;
                        let target_path = if cfg!(target_os = "macos") {
                            install.bundle_path
                        } else {
                            install.executable_path
                        };
                        let outcome = tokio::task::spawn_blocking(move || {
                            ensure_proxy_bridge_for_gemini(
                                "enabled",
                                eff_proxy.as_deref(),
                                target_path.as_deref(),
                                dns_enabled,
                                force_restart,
                            )
                        })
                        .await??;
                        let (msg_zh, msg_en) = match outcome {
                            ProxyBridgeStartOutcome::Running {
                                pid,
                                reused_existing,
                                redacted_proxy,
                            } => {
                                if reused_existing {
                                    (
                                        format!(
                                            "ProxyBridge 免 TUN 透明代理已在运行（PID {pid} -> {redacted_proxy}）。"
                                        ),
                                        format!(
                                            "ProxyBridge already running (PID {pid} -> {redacted_proxy})."
                                        ),
                                    )
                                } else {
                                    (
                                        format!(
                                            "已启动 ProxyBridge 免 TUN 透明代理（PID {pid} -> {redacted_proxy}），仅接管 Gemini 进程流量，现在可直接点击登录 Gemini.app。"
                                        ),
                                        format!(
                                            "Started ProxyBridge no-TUN transparent proxy (PID {pid} -> {redacted_proxy}) for Gemini."
                                        ),
                                    )
                                }
                            }
                            ProxyBridgeStartOutcome::AwaitingSystemApproval {
                                redacted_proxy, ..
                            } => (
                                format!(
                                    "ProxyBridge 已提交系统扩展激活（目标 {redacted_proxy}），但尚未放行！请点击「打开系统设置授权」→ 通用 → 登录项与扩展 → 网络扩展 (i) 开启 ProxyBridge 开关（并在代理配置弹窗点允许），待变为绿色「免 TUN 接管中」后再登录 Gemini.app。"
                                ),
                                "ProxyBridge is waiting for one-time approval in System Settings -> General -> Login Items & Extensions -> Network Extensions.".to_string(),
                            ),
                            ProxyBridgeStartOutcome::SkippedDirect => (
                                "当前 Gemini 代理模式为直连（direct）或未配置上游代理节点，请先在上方或「代理池与全局设置」选择 http/socks5 代理。".to_string(),
                                "Current Gemini proxy is direct/unset; select an http/socks5 proxy first.".to_string(),
                            ),
                            ProxyBridgeStartOutcome::NotInstalled
                            | ProxyBridgeStartOutcome::Disabled => (
                                "未能启动 ProxyBridge，请先安装开源 ProxyBridge 客户端。".to_string(),
                                "Could not start ProxyBridge; please install it first.".to_string(),
                            ),
                        };
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: msg_zh,
                            message_en: msg_en,
                            accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                            detect: Some(provider.detect_host_installation()),
                        })?)
                    }
                    "stop_proxy_bridge" => {
                        let stopped =
                            tokio::task::spawn_blocking(stop_managed_proxy_bridge).await??;
                        let (msg_zh, msg_en) = if stopped {
                            (
                                "已优雅停止 Swivox 托管的 ProxyBridge 透明代理并清理规则。".to_string(),
                                "Gracefully stopped managed ProxyBridge transparent proxy."
                                    .to_string(),
                            )
                        } else {
                            (
                                "当前没有运行中的 Swivox 托管 ProxyBridge 进程。".to_string(),
                                "No managed ProxyBridge process is currently running.".to_string(),
                            )
                        };
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: msg_zh,
                            message_en: msg_en,
                            accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                            detect: Some(provider.detect_host_installation()),
                        })?)
                    }
                    "toggle_proxy_bridge_auto" => {
                        let cur = load_gemini_state();
                        let next_mode = if cur.proxy_bridge_mode.eq_ignore_ascii_case("disabled") {
                            "auto"
                        } else {
                            "disabled"
                        };
                        set_gemini_proxy_bridge_mode(next_mode)?;
                        let (msg_zh, msg_en) = if next_mode == "auto" {
                            (
                                "已开启 ProxyBridge 自动联动：启动或切换 Gemini 账号时自动启用免 TUN 按进程透明代理。".to_string(),
                                "Enabled ProxyBridge auto-link on Gemini launch and account switch.".to_string(),
                            )
                        } else {
                            (
                                "已关闭 ProxyBridge 自动联动并停止托管隧道（退回纯环境变量 / 系统 TUN 模式）。".to_string(),
                                "Disabled ProxyBridge auto-link and stopped managed tunnel.".to_string(),
                            )
                        };
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: msg_zh,
                            message_en: msg_en,
                            accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                            detect: Some(provider.detect_host_installation()),
                        })?)
                    }
                    "toggle_proxy_bridge_dns" => {
                        let cur = load_gemini_state();
                        let next_dns = !cur.proxy_bridge_dns_enabled;
                        set_gemini_proxy_bridge_dns_enabled(next_dns)?;
                        let pb = inspect_proxy_bridge_status();
                        if pb.managed_running {
                            let state_after = load_gemini_state();
                            let active_acc = state_after
                                .active_account_id
                                .as_deref()
                                .and_then(|id| state_after.accounts.iter().find(|a| a.id == id));
                            if let Ok(eff_proxy) =
                                effective_proxy_for_gemini_account(active_acc, &state_after)
                            {
                                let install =
                                    discover_gemini_installation(Some(&state_after.custom_app_path));
                                let target_path = if cfg!(target_os = "macos") {
                                    install.bundle_path
                                } else {
                                    install.executable_path
                                };
                                let _ = tokio::task::spawn_blocking(move || {
                                    ensure_proxy_bridge_for_gemini(
                                        "enabled",
                                        eff_proxy.as_deref(),
                                        target_path.as_deref(),
                                        next_dns,
                                        true,
                                    )
                                })
                                .await;
                            }
                        }
                        let (msg_zh, msg_en) = if next_dns {
                            (
                                "已开启 macOS DNS 代理与域名透传（防 DNS 污染，推荐开启）。"
                                    .to_string(),
                                "Enabled macOS DNS proxy & domain forwarding.".to_string(),
                            )
                        } else {
                            (
                                "已关闭 macOS DNS 代理透传（仅按 IP 转发流量）。".to_string(),
                                "Disabled macOS DNS proxy forwarding.".to_string(),
                            )
                        };
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: msg_zh,
                            message_en: msg_en,
                            accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                            detect: Some(provider.detect_host_installation()),
                        })?)
                    }
                    "quit_proxy_bridge_gui" => {
                        let closed = tokio::task::spawn_blocking(quit_proxy_bridge_gui).await??;
                        let (msg_zh, msg_en) = if closed {
                            (
                                "已退出 ProxyBridge GUI 窗口，现在可由 Swivox 接管免 TUN 透明代理。"
                                    .to_string(),
                                "Quit ProxyBridge GUI; Swivox can now manage the extension."
                                    .to_string(),
                            )
                        } else {
                            (
                                "未检测到运行中的 ProxyBridge GUI 窗口（或需手动在菜单栏退出）。"
                                    .to_string(),
                                "ProxyBridge GUI is not running or requires manual quit."
                                    .to_string(),
                            )
                        };
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: msg_zh,
                            message_en: msg_en,
                            accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                            detect: Some(provider.detect_host_installation()),
                        })?)
                    }
                    "probe_oauth_connectivity" => {
                        let state = load_gemini_state();
                        let active_acc = state
                            .active_account_id
                            .as_deref()
                            .and_then(|id| state.accounts.iter().find(|a| a.id == id));
                        let eff_proxy = effective_proxy_for_gemini_account(active_acc, &state)?;
                        let probe = probe_gemini_oauth_connectivity(eff_proxy.as_deref()).await;
                        let pb = inspect_proxy_bridge_status();
                        let advice_zh = if probe.direct_ok {
                            "当前网络（或 TUN）可直连 Google OAuth，官方 Gemini.app 可直接完成登录。"
                        } else if pb.managed_running {
                            "直连受阻，但 ProxyBridge 免 TUN 透明代理运行中，Gemini.app 的 OAuth 请求将自动改走上游代理。"
                        } else if pb.installed {
                            "直连受阻（Gemini.app 的 CURLOPT_NOPROXY=* 会超时），请点击「启动免 TUN 透明代理」后登录。"
                        } else {
                            "直连受阻（Gemini.app 的 CURLOPT_NOPROXY=* 会超时），建议安装开源 ProxyBridge 免 TUN 代理，或在代理软件开启 TUN。"
                        };
                        let advice_en = if probe.direct_ok {
                            "Direct/TUN access to Google OAuth is reachable; official Gemini.app can sign in directly."
                        } else if pb.managed_running {
                            "Direct access is blocked, but ProxyBridge no-TUN proxy is active and will route Gemini.app OAuth traffic."
                        } else if pb.installed {
                            "Direct access is blocked (Gemini.app sets CURLOPT_NOPROXY=*); click 'Start No-TUN Proxy' before signing in."
                        } else {
                            "Direct access is blocked (Gemini.app sets CURLOPT_NOPROXY=*); install ProxyBridge or enable TUN in your proxy client."
                        };
                        let proxy_part = probe
                            .proxy_detail
                            .as_deref()
                            .map(|d| format!("；{d}"))
                            .unwrap_or_default();
                        let proxy_part_en = probe
                            .proxy_detail_en
                            .as_deref()
                            .map(|d| format!("; {d}"))
                            .unwrap_or_default();
                        let msg_zh = format!(
                            "OAuth 连通性检测：{}{proxy_part}。{advice_zh}",
                            probe.direct_detail
                        );
                        let msg_en = format!(
                            "OAuth connectivity: {}{proxy_part_en}. {advice_en}",
                            probe.direct_detail_en
                        );
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: msg_zh,
                            message_en: msg_en,
                            accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                            detect: Some(provider.detect_host_installation()),
                        })?)
                    }
                    "toggle_disable_gemini_autostart" => {
                        let cur = load_gemini_state();
                        let next_enabled = !cur.disable_gemini_autostart;
                        let updated = set_gemini_disable_autostart(next_enabled)?;
                        let (msg_zh, msg_en) = if next_enabled {
                            let custom_path = updated.custom_app_path.clone();
                            let outcome = tokio::task::spawn_blocking(move || {
                                apply_disable_gemini_autostart(true, Some(&custom_path), true)
                            })
                            .await??;
                            let mut parts_zh = vec!["已开启「禁止 Gemini 自启动」守护".to_string()];
                            if outcome.prefs_updated {
                                parts_zh.push("已锁止客户端自启偏好".to_string());
                            }
                            if outcome.unregistered_login_item {
                                parts_zh.push("已下发系统登录项注销指令".to_string());
                            }
                            if outcome.stopped_launcher_pids > 0 {
                                parts_zh.push(format!(
                                    "已停止 {} 个后台启动器进程",
                                    outcome.stopped_launcher_pids
                                ));
                            }
                            if !outcome.removed_external_entries.is_empty() {
                                parts_zh.push(format!(
                                    "已清理 {} 项外部自启条目",
                                    outcome.removed_external_entries.len()
                                ));
                            }
                            (
                                format!("{}。", parts_zh.join("，")),
                                "Enabled Gemini autostart block and cleared active login items."
                                    .to_string(),
                            )
                        } else {
                            (
                                "已关闭「禁止 Gemini 自启动」自动守护（不会擅自开启开机自启，后续由 Gemini 客户端自行管理）。"
                                    .to_string(),
                                "Disabled Gemini autostart guard (Gemini can now manage its own login item setting)."
                                    .to_string(),
                            )
                        };
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: msg_zh,
                            message_en: msg_en,
                            accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                            detect: Some(provider.detect_host_installation()),
                        })?)
                    }
                    "enforce_disable_gemini_autostart" => {
                        let cur = load_gemini_state();
                        let custom_path = cur.custom_app_path.clone();
                        let guard_enabled = cur.disable_gemini_autostart;
                        let outcome = tokio::task::spawn_blocking(move || {
                            apply_disable_gemini_autostart(guard_enabled, Some(&custom_path), true)
                        })
                        .await??;
                        let mut parts_zh = vec!["已执行 Gemini 自启动清理与禁止".to_string()];
                        if outcome.prefs_updated {
                            parts_zh.push("已锁止防注册偏好".to_string());
                        }
                        if outcome.unregistered_login_item {
                            parts_zh.push("已注销系统登录项".to_string());
                        }
                        if outcome.stopped_launcher_pids > 0 {
                            parts_zh.push(format!(
                                "已停止 {} 个后台启动器进程",
                                outcome.stopped_launcher_pids
                            ));
                        }
                        if !outcome.removed_external_entries.is_empty() {
                            parts_zh.push(format!(
                                "已清理 {} 项外部自启条目",
                                outcome.removed_external_entries.len()
                            ));
                        }
                        if !outcome.status.autostart_active && !outcome.status.launcher_running {
                            parts_zh.push("当前已无活跃自启动项".to_string());
                        }
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: format!("{}。", parts_zh.join("，")),
                            message_en: "Cleaned and blocked Gemini autostart entries.".to_string(),
                            accounts_snapshot: Some(build_standard_gemini_accounts_snapshot()),
                            detect: Some(provider.detect_host_installation()),
                        })?)
                    }
                    other => bail!("未知的 Gemini 自定义动作: {other}"),
                }
            }
            "mcp.snapshot" => {
                let custom = load_gemini_state().custom_app_path;
                let snap = crate::mcp::load_and_heal_gemini_mcp_snapshot(Some(&custom)).await?;
                Ok(serde_json::to_value(map_gemini_mcp_to_standard(snap))?)
            }
            "mcp.upsert" => {
                let custom = load_gemini_state().custom_app_path;
                let entry_val = params.get("server").cloned().unwrap_or(params);
                let std_entry: StandardMcpServerEntry = serde_json::from_value(entry_val)?;
                let snap = crate::mcp::upsert_and_sync_gemini_mcp_server(
                    map_standard_mcp_entry_to_gemini(std_entry),
                    Some(&custom),
                )
                .await?;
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
                    crate::mcp::toggle_and_sync_gemini_mcp_server(id, enabled, Some(&custom))
                        .await?;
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
                let snap =
                    crate::mcp::install_and_sync_bundled_mcp_preset(preset_id, Some(&custom))
                        .await?;
                Ok(serde_json::to_value(map_gemini_mcp_to_standard(snap))?)
            }
            "mcp.import_json" => {
                let custom = load_gemini_state().custom_app_path;
                let raw_json = params
                    .get("rawJson")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let snap =
                    crate::mcp::import_and_sync_gemini_mcp_json(raw_json, Some(&custom)).await?;
                Ok(serde_json::to_value(map_gemini_mcp_to_standard(snap))?)
            }
            "mcp.sync_tools" => {
                let custom = load_gemini_state().custom_app_path;
                let target_id = params
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let restart_client = params
                    .get("restartClient")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let snap =
                    crate::mcp::sync_gemini_mcp_tools(target_id, restart_client, Some(&custom))
                        .await?;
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

    async fn on_shutdown(&self, ctx: &PluginRuntimeContext) {
        bind_gemini_runtime_context(ctx);
        crate::accounts::cancel_gemini_oauth();
        let _ = tokio::task::spawn_blocking(stop_managed_proxy_bridge).await;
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
    fn probes_loopback_http_mcp_and_hydrates_swiftdata_operations_without_touching_1p_rows() {
        use swivox_core::rusqlite::{Connection, params};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        use crate::mcp::{
            convert_mcp_tools_json_to_operations, delete_swiftdata_mcp_server_at,
            is_gemini_loopback_http_url, parse_mcp_http_rpc_body,
            set_gemini_mcp_swiftdata_store_path_for_tests, upsert_and_sync_gemini_mcp_server,
        };

        assert!(is_gemini_loopback_http_url("http://127.0.0.1:28766/mcp"));
        assert!(is_gemini_loopback_http_url("http://localhost:8080/mcp"));
        assert!(is_gemini_loopback_http_url("http://[::1]:9000/mcp"));
        assert!(!is_gemini_loopback_http_url("https://mcp.example.com/sse"));

        // 验证 SSE Streamable HTTP 帧解析
        let sse_frame = "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[]}}\r\n\r\n";
        let parsed_sse = parse_mcp_http_rpc_body(sse_frame, 2).expect("parse SSE JSON-RPC");
        assert_eq!(parsed_sse["id"], 2);

        // 验证 McpOperationInfo 序列化精确键名（尤其 inputSchemaJSON 大写 JSON）
        let ops = convert_mcp_tools_json_to_operations(&[serde_json::json!({
            "name": "read_file",
            "description": "Read file contents",
            "annotations": { "readOnlyHint": true, "destructiveHint": false },
            "inputSchema": { "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] }
        })]);
        assert_eq!(ops.len(), 1);
        let serialized = serde_json::to_value(&ops[0]).unwrap();
        assert_eq!(serialized["name"], "read_file");
        assert_eq!(serialized["readOnlyHint"], true);
        assert_eq!(serialized["destructiveHint"], false);
        let schema_b64 = serialized["inputSchemaJSON"]
            .as_str()
            .expect("inputSchemaJSON must serialize as Base64 for Swift Foundation.Data?");
        assert!(crate::mcp::is_valid_base64_json_object(schema_b64));
        let decoded_schema = String::from_utf8(
            base64::Engine::decode(&base64::engine::general_purpose::STANDARD, schema_b64).unwrap(),
        )
        .unwrap();
        assert!(decoded_schema.contains("\"path\""));

        let tmp = TempDir::new().unwrap();
        let mcp_path = tmp.path().join(".gemini/config/mcp_config.json");
        let store_path = tmp.path().join("Data/custom-local-mcp-servers.store");
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        std::fs::create_dir_all(store_path.parent().unwrap()).unwrap();

        // 构造对齐 Gemini.app SwiftData 的 SQLite 表结构与 1P 内置行（git, ZISBUNDLED=1）
        {
            let conn = Connection::open(&store_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE Z_PRIMARYKEY (Z_ENT INTEGER PRIMARY KEY, Z_NAME VARCHAR, Z_SUPER INTEGER, Z_MAX INTEGER);
                 INSERT INTO Z_PRIMARYKEY VALUES (1, 'PersistentCustomLocalMcpServer', 0, 8);
                 CREATE TABLE ZPERSISTENTCUSTOMLOCALMCPSERVER (
                     Z_PK INTEGER PRIMARY KEY,
                     Z_ENT INTEGER,
                     Z_OPT INTEGER,
                     ZISBUNDLED INTEGER,
                     ZCOMMAND VARCHAR,
                     ZID VARCHAR,
                     ZNAME VARCHAR,
                     ZSERVERDESCRIPTION VARCHAR,
                     ZARGUMENTS BLOB,
                     ZENVIRONMENTVARIABLES BLOB,
                     ZSANDBOXCONFIGDATA BLOB,
                     ZSUPPORTEDOPERATIONSDATA BLOB
                 );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO ZPERSISTENTCUSTOMLOCALMCPSERVER VALUES (1, 1, 1, 1, 'git_mcp_server', 'git', 'Git', '1P rule', X'7B7D', X'7B7D', X'', ?1)",
                params![br#"[{"name":"git_status","readOnlyHint":true}]"#.to_vec()],
            )
            .unwrap();
        }

        let prev_mcp = set_gemini_mcp_config_path_for_tests(Some(mcp_path));
        let prev_store = set_gemini_mcp_swiftdata_store_path_for_tests(Some(store_path.clone()));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let server_task = tokio::spawn(async move {
                for _ in 0..3 {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 2048];
                    loop {
                        let n = stream.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&raw);
                        if let Some((hdrs, body)) = text.split_once("\r\n\r\n") {
                            let expected_len = hdrs
                                .lines()
                                .find_map(|line| {
                                    let (k, v) = line.split_once(':')?;
                                    k.trim()
                                        .eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())
                                        .flatten()
                                })
                                .unwrap_or(0);
                            if body.len() >= expected_len {
                                break;
                            }
                        }
                    }
                    let req_text = String::from_utf8_lossy(&raw);
                    let body_json = if req_text.contains("\"initialize\"") {
                        r#"{"jsonrpc":"2.0","id":1,"result":{"capabilities":{"tools":{}},"instructions":"Local HTML1 workspace tools"}}"#
                    } else if req_text.contains("\"tools/list\"") {
                        r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"server_info","description":"Server metadata","annotations":{"readOnlyHint":true,"destructiveHint":false},"inputSchema":{"type":"object","properties":{}}},{"name":"exec_command","description":"Execute command","annotations":{"readOnlyHint":false,"destructiveHint":true},"inputSchema":{"type":"object","properties":{"cmd":{"type":"string"}},"required":["cmd"]}}]}}"#
                    } else {
                        "{}"
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sess-demo\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body_json.len(),
                        body_json
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            });

            let snap = upsert_and_sync_gemini_mcp_server(
                GeminiMcpServerEntry {
                    id: "html1".to_string(),
                    transport: McpTransport::Http,
                    url: format!("http://{addr}/mcp"),
                    headers: vec![McpKeyValue {
                        key: "Authorization".to_string(),
                        value: "Bearer secret-token-123".to_string(),
                    }],
                    enabled: true,
                    ..Default::default()
                },
                None,
            )
            .await
            .expect("upsert and sync html1");

            server_task.abort();

            let html1 = snap.servers.iter().find(|s| s.id == "html1").unwrap();
            assert_eq!(html1.synced_tool_count, Some(2));
            assert_eq!(html1.status_tone.as_deref(), Some("good"));

            // 校验 SwiftData 表已写入 Z_PK=9 的 html1 行且 ZCOMMAND 指向桥接二进制、ZSANDBOXCONFIGDATA 为 NULL、敏感 Header 仅存于环境变量
            let conn = Connection::open(&store_path).unwrap();
            type StoredRowTuple = (
                i64,
                i64,
                String,
                Vec<u8>,
                Vec<u8>,
                Option<Vec<u8>>,
                String,
                Vec<u8>,
            );
            let (pk, is_bundled, zcmd, zargs, zenv, zsbx, desc, ops_raw): StoredRowTuple = conn
                .query_row(
                    "SELECT Z_PK, ZISBUNDLED, ZCOMMAND, ZARGUMENTS, ZENVIRONMENTVARIABLES, ZSANDBOXCONFIGDATA, ZSERVERDESCRIPTION, ZSUPPORTEDOPERATIONSDATA FROM ZPERSISTENTCUSTOMLOCALMCPSERVER WHERE ZID = 'html1'",
                    [],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                            r.get(6)?,
                            r.get(7)?,
                        ))
                    },
                )
                .unwrap();
            assert_eq!(pk, 9);
            assert_eq!(is_bundled, 0);
            assert!(
                zcmd.contains("swivox-plugin-gemini"),
                "expected bridge binary in ZCOMMAND, got {zcmd}"
            );
            assert!(!zcmd.starts_with("http://"));
            assert!(zsbx.is_none(), "ZSANDBOXCONFIGDATA must be SQL NULL");
            let expected_args = crate::mcp::encode_nskeyedarchiver_string_array_bplist(&[
                "--mcp-http-stdio-bridge".to_string(),
                "--url".to_string(),
                format!("http://{addr}/mcp"),
            ]);
            assert_eq!(zargs, expected_args);
            let env_str = String::from_utf8(zenv).unwrap();
            assert!(env_str.contains(crate::mcp::MCP_BRIDGE_HEADERS_ENV_KEY));
            assert!(env_str.contains("Bearer secret-token-123"));
            assert!(
                !String::from_utf8_lossy(&zargs).contains("secret-token-123"),
                "secret headers must never be placed in CLI ZARGUMENTS"
            );
            assert_eq!(desc, "Local HTML1 workspace tools");
            let ops_str = String::from_utf8(ops_raw).unwrap();
            assert!(ops_str.contains("\"server_info\""));
            assert!(ops_str.contains("\"exec_command\""));
            assert!(ops_str.contains("\"inputSchemaJSON\""));
            let ops_parsed: Vec<serde_json::Value> = serde_json::from_str(&ops_str).unwrap();
            assert_eq!(ops_parsed.len(), 2);
            for op in &ops_parsed {
                let b64 = op["inputSchemaJSON"]
                    .as_str()
                    .expect("inputSchemaJSON must be Base64 string for Swift Foundation.Data?");
                assert!(
                    crate::mcp::is_valid_base64_json_object(b64),
                    "inputSchemaJSON must decode from Base64 into a valid JSON schema object, got {b64}"
                );
            }

            let z_max: i64 = conn
                .query_row(
                    "SELECT Z_MAX FROM Z_PRIMARYKEY WHERE Z_ENT = 1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(z_max, 9);

            // 模拟旧版本遗留的损坏行（ZCOMMAND 直接写了 http:// URL、ZSANDBOXCONFIGDATA 为空字节串 b""、且 inputSchemaJSON 为非 Base64 裸 JSON 串），验证离线自愈迁移
            let legacy_raw_ops = br#"[{"name":"server_info","description":"legacy","readOnlyHint":true,"destructiveHint":false,"inputSchemaJSON":"{\"type\":\"object\"}"}]"#;
            conn.execute(
                "UPDATE ZPERSISTENTCUSTOMLOCALMCPSERVER SET ZCOMMAND = ?1, ZARGUMENTS = ?2, ZSANDBOXCONFIGDATA = ?3, ZSUPPORTEDOPERATIONSDATA = ?4 WHERE ZID = 'html1'",
                params![
                    format!("http://{addr}/mcp"),
                    crate::mcp::EMPTY_NSKEYEDARCHIVER_NSARRAY_BPLIST,
                    &[] as &[u8],
                    legacy_raw_ops.as_slice()
                ],
            )
            .unwrap();
            let stale_snap = load_gemini_mcp_snapshot(None).unwrap();
            let stale_html1 = stale_snap.servers.iter().find(|s| s.id == "html1").unwrap();
            assert_eq!(stale_html1.status_tone.as_deref(), Some("warn"));

            let healed_cnt = crate::mcp::ensure_enabled_gemini_mcp_tools_hydrated(None).await;
            assert_eq!(healed_cnt, 1);
            let (healed_cmd, healed_sbx, healed_ops_raw): (String, Option<Vec<u8>>, Vec<u8>) = conn
                .query_row(
                    "SELECT ZCOMMAND, ZSANDBOXCONFIGDATA, ZSUPPORTEDOPERATIONSDATA FROM ZPERSISTENTCUSTOMLOCALMCPSERVER WHERE ZID = 'html1'",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap();
            assert!(healed_cmd.contains("swivox-plugin-gemini"));
            assert!(healed_sbx.is_none());
            let healed_ops: Vec<serde_json::Value> =
                serde_json::from_slice(&healed_ops_raw).unwrap();
            assert!(
                crate::mcp::is_valid_base64_json_object(
                    healed_ops[0]["inputSchemaJSON"].as_str().unwrap()
                ),
                "healed row must have Base64 inputSchemaJSON"
            );

            // 停用 html1 时应同步移除 SwiftData 中的 ZISBUNDLED=0 行，而 1P git 行完好无损
            let _ = set_gemini_mcp_server_enabled("html1", false, None).unwrap();
            let html1_after_disable: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM ZPERSISTENTCUSTOMLOCALMCPSERVER WHERE ZID = 'html1'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(html1_after_disable, 0);

            // 尝试删除 1P 保留 ID 必须被拒绝
            assert!(!delete_swiftdata_mcp_server_at(&store_path, "git").unwrap());
            let git_still_there: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM ZPERSISTENTCUSTOMLOCALMCPSERVER WHERE ZID = 'git' AND ZISBUNDLED = 1",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(git_still_there, 1);
        });

        set_gemini_mcp_swiftdata_store_path_for_tests(prev_store);
        set_gemini_mcp_config_path_for_tests(prev_mcp);
    }

    #[test]
    fn encodes_nskeyedarchiver_bplist_and_schema_base64_accurately() {
        use crate::mcp::{
            EMPTY_NSKEYEDARCHIVER_NSARRAY_BPLIST, encode_nskeyedarchiver_string_array_bplist,
            is_valid_base64_json_object, normalize_input_schema_base64,
        };

        assert_eq!(
            encode_nskeyedarchiver_string_array_bplist(&[]),
            EMPTY_NSKEYEDARCHIVER_NSARRAY_BPLIST
        );
        let b64 = normalize_input_schema_base64(r#"{"type":"object","properties":{}}"#)
            .expect("normalize raw schema");
        assert!(is_valid_base64_json_object(&b64));
        assert_eq!(normalize_input_schema_base64(&b64).as_deref(), Some(b64.as_str()));
        assert!(!is_valid_base64_json_object(r#"{"type":"object"}"#));

        let args = vec![
            "--mcp-http-stdio-bridge".to_string(),
            "--url".to_string(),
            "http://127.0.0.1:28766/mcp".to_string(),
            "--label=中文参数".to_string(),
        ];
        let bplist = encode_nskeyedarchiver_string_array_bplist(&args);
        assert!(bplist.starts_with(b"bplist00"));

        #[cfg(target_os = "macos")]
        {
            let tmp = TempDir::new().unwrap();
            let plist_file = tmp.path().join("args.bplist");
            std::fs::write(&plist_file, &bplist).unwrap();
            let status = std::process::Command::new("/usr/bin/plutil")
                .args(["-lint", "-s"])
                .arg(&plist_file)
                .status()
                .expect("run plutil -lint");
            assert!(status.success(), "plutil -lint rejected generated bplist00");
        }
    }

    #[test]
    fn bridges_stdio_jsonrpc_and_sse_with_session_recovery() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use serde_json::Value;
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        use crate::mcp::run_mcp_http_stdio_bridge_io;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let step = Arc::new(AtomicUsize::new(0));
            let step_srv = step.clone();

            let server_task = tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let idx = step_srv.fetch_add(1, Ordering::SeqCst);
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 2048];
                    loop {
                        let n = stream.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&raw);
                        if let Some((hdrs, body)) = text.split_once("\r\n\r\n") {
                            let expected_len = hdrs
                                .lines()
                                .find_map(|line| {
                                    let (k, v) = line.split_once(':')?;
                                    k.trim()
                                        .eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim().parse::<usize>().ok())
                                        .flatten()
                                })
                                .unwrap_or(0);
                            if body.len() >= expected_len {
                                break;
                            }
                        }
                    }
                    let req_text = String::from_utf8_lossy(&raw).to_string();
                    if req_text.starts_with("DELETE ") {
                        let _ = stream
                            .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                        break;
                    }
                    assert!(
                        req_text.to_ascii_lowercase().contains("x-custom-token: tok-abc"),
                        "missing custom bridge header in request #{idx}: {req_text}"
                    );

                    let resp = match idx {
                        // 0: 初次 initialize -> sid-1
                        0 => {
                            let body = r#"{"jsonrpc":"2.0","id":"init-uuid-1","result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}}}}"#;
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sid-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        }
                        // 1: notifications/initialized -> 202 Accepted 空响应体
                        1 => {
                            assert!(req_text.to_ascii_lowercase().contains("mcp-session-id: sid-1"));
                            "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                .to_string()
                        }
                        // 2: tools/call -> SSE 流（含服务端通知 + 最终结果）
                        2 => {
                            assert!(req_text.to_ascii_lowercase().contains("mcp-session-id: sid-1"));
                            let sse = "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{\"level\":\"info\"}}\r\n\r\nevent: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":\"call-uuid-2\",\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"html1-tool-ok\"}]}}\r\n\r\n";
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                sse.len(),
                                sse
                            )
                        }
                        // 3: 模拟服务端重启后旧 sid-1 失效返回 404
                        3 => {
                            "HTTP/1.1 404 Not Found\r\nContent-Length: 15\r\nConnection: close\r\n\r\nSession expired"
                                .to_string()
                        }
                        // 4: 桥接器自动重放 initialize -> 颁发新 sid-2
                        4 => {
                            let body = r#"{"jsonrpc":"2.0","id":"init-uuid-1","result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}}}}"#;
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: sid-2\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        }
                        // 5: 桥接器自动补发 notifications/initialized (sid-2)
                        5 => {
                            assert!(req_text.to_ascii_lowercase().contains("mcp-session-id: sid-2"));
                            "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                                .to_string()
                        }
                        // 6: 桥接器带新 sid-2 重试原请求成功
                        _ => {
                            assert!(req_text.to_ascii_lowercase().contains("mcp-session-id: sid-2"));
                            let body = r#"{"jsonrpc":"2.0","id":99,"result":{"tools":[{"name":"read_file"}]}}"#;
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        }
                    };
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            });

            let (mut client_to_bridge, bridge_stdin) = tokio::io::duplex(65_536);
            let (bridge_stdout, bridge_to_client) = tokio::io::duplex(65_536);
            let url = format!("http://{addr}/mcp");
            let hdrs = vec![McpKeyValue {
                key: "X-Custom-Token".to_string(),
                value: "tok-abc".to_string(),
            }];
            let bridge_task = tokio::spawn(async move {
                run_mcp_http_stdio_bridge_io(&url, &hdrs, bridge_stdin, bridge_stdout).await
            });

            let mut out_reader = BufReader::new(bridge_to_client);
            let mut line = String::new();

            // 1) initialize + notifications/initialized
            client_to_bridge
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"id\":\"init-uuid-1\",\"method\":\"initialize\",\"params\":{}}\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n",
                )
                .await
                .unwrap();
            line.clear();
            out_reader.read_line(&mut line).await.unwrap();
            let v1: Value = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(v1["id"], "init-uuid-1");

            // 2) Content-Length 帧格式的 tools/call -> 应收到 1 条服务端通知 + 1 条最终 SSE 响应（且之前的 202 空通知未污染输出流）
            let call_json = r#"{"jsonrpc":"2.0","id":"call-uuid-2","method":"tools/call","params":{"name":"read_file"}}"#;
            let framed = format!("Content-Length: {}\r\n\r\n{}", call_json.len(), call_json);
            client_to_bridge.write_all(framed.as_bytes()).await.unwrap();

            line.clear();
            out_reader.read_line(&mut line).await.unwrap();
            let v_notif: Value = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(v_notif["method"], "notifications/message");

            line.clear();
            out_reader.read_line(&mut line).await.unwrap();
            let v_call: Value = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(v_call["id"], "call-uuid-2");
            assert_eq!(v_call["result"]["content"][0]["text"], "html1-tool-ok");

            // 3) 服务端会话过期 404 后自动重握手并透明返回结果
            client_to_bridge
                .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"tools/list\"}\n")
                .await
                .unwrap();
            line.clear();
            out_reader.read_line(&mut line).await.unwrap();
            let v_recovered: Value = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(v_recovered["id"], 99);
            assert_eq!(v_recovered["result"]["tools"][0]["name"], "read_file");

            drop(client_to_bridge);
            bridge_task.await.unwrap().expect("bridge exited cleanly");
            server_task.abort();
        });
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

    #[test]
    fn gemini_autostart_guard_state_persists_and_exposes_enhance_card() {
        let tmp = TempDir::new().unwrap();
        let acc_path = tmp.path().join("accounts.json");
        let prev = crate::accounts::set_gemini_accounts_path_for_tests(Some(acc_path));

        let initial = load_gemini_state();
        assert!(!initial.disable_gemini_autostart);
        let card_off = super::build_gemini_autostart_guard_custom_card(&initial);
        assert_eq!(card_off.id, "gemini-autostart-guard");
        assert!(
            card_off
                .actions
                .iter()
                .any(|a| a.action_id == "toggle_disable_gemini_autostart" && a.variant == "primary")
        );
        assert!(
            card_off
                .actions
                .iter()
                .any(|a| a.action_id == "enforce_disable_gemini_autostart")
        );

        let updated = crate::accounts::set_gemini_disable_autostart(true).unwrap();
        assert!(updated.disable_gemini_autostart);
        assert!(load_gemini_state().disable_gemini_autostart);

        let card_on = super::build_gemini_autostart_guard_custom_card(&updated);
        assert!(
            card_on
                .actions
                .iter()
                .any(|a| a.action_id == "toggle_disable_gemini_autostart" && a.variant == "outline")
        );

        crate::accounts::set_gemini_accounts_path_for_tests(prev);
    }

    #[test]
    fn mcp_http_stdio_bridge_ignores_202_empty_body_for_client_responses_and_recovers_from_bad_json() {
        use crate::mcp::run_mcp_http_stdio_bridge_io;
        use serde_json::Value;
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();

            let server_task = tokio::spawn(async move {
                for idx in 0..2usize {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        break;
                    };
                    let mut buf = [0u8; 4096];
                    let _ = stream.read(&mut buf).await;
                    let resp = match idx {
                        // 0: 客户端回传 sampling/roots JSON-RPC Response -> 202 Accepted 空响应体
                        0 => "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_string(),
                        // 1: 正常 ping 请求
                        _ => {
                            let body = r#"{"jsonrpc":"2.0","id":7,"result":{}}"#;
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                body.len(),
                                body
                            )
                        }
                    };
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            });

            let (mut client_to_bridge, bridge_stdin) = tokio::io::duplex(32_768);
            let (bridge_stdout, bridge_to_client) = tokio::io::duplex(32_768);
            let url = format!("http://{addr}/mcp");
            let bridge_task = tokio::spawn(async move {
                run_mcp_http_stdio_bridge_io(&url, &[], bridge_stdin, bridge_stdout).await
            });

            let mut out_reader = BufReader::new(bridge_to_client);
            // 发送 1 条客户端响应帧（无 method，不应产生伪 -32000 错误）+ 1 条畸形帧（返回 -32700 但桥接不退出）+ 1 条正常请求
            client_to_bridge
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"id\":\"srv-req-1\",\"result\":{\"roots\":[]}}\n{not-valid-json}\n{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n",
                )
                .await
                .unwrap();

            let mut line = String::new();
            out_reader.read_line(&mut line).await.unwrap();
            let v_parse_err: Value = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(v_parse_err["error"]["code"], -32700);

            line.clear();
            out_reader.read_line(&mut line).await.unwrap();
            let v_ping: Value = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(v_ping["id"], 7);
            assert!(v_ping.get("result").is_some());

            drop(client_to_bridge);
            bridge_task.await.unwrap().expect("bridge exited cleanly");
            server_task.abort();
        });
    }
}
