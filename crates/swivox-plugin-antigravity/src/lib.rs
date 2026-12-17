//! Google Antigravity（Desktop + IDE）独立 `--stdio-rpc` 服务商插件实现。
//!
//! 承载多账号 Google OAuth PKCE、Cloud Code 5h/7d 分组配额、`state.vscdb` + Keyring + `~/.gemini` 热切号、
//! 每号独立设备指纹隔离与原始基线保护、免 TUN 隔离代理启动及点灯人（Lamplighter）5h 自动点火。

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::bail;
use async_trait::async_trait;
use chrono::Utc;
use serde_json::{Value, json};
use swivox_core::antigravity::{
    self, AntigravityAccountView, AntigravityClientKind, AntigravityQuotaSnapshot,
    DEFAULT_ANTIGRAVITY_CDP_PORT, desktop_user_data_dir, discover_installation,
    ensure_background_enhance_supervisor, ide_user_data_dir, load_antigravity_state,
};
use swivox_core::lamplighter::{
    config::LamplighterConfig,
    ignite::execute_ignition_once,
    providers::{RawQuotaGroup, UnifiedCredential},
    store as ll_store,
};
use swivox_plugin_api::{
    HealthCardItem, HostClientDetection, LaunchTargetStatus, PluginCacheRootSpec,
    PluginDescriptor, PluginLamplighterAccount, PluginRuntimeContext, PluginRuntimeSummary,
    ProviderPlugin, StandardAccountItem, StandardAccountsSnapshot, StandardActionResult,
    StandardCustomActionSpec, StandardCustomCard, StandardExportResult,
    StandardLamplighterIgniteResult, StandardLamplighterQuotaGroup, StandardLamplighterWindow,
    StandardLaunchOutcome, StandardOAuthStartSession, StandardQuotaGroupBar,
    StandardQuotaWindowBar, StdioPluginHandler,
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
            supported_platforms: &["macOS", "Windows"],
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
        let cdp_port = if state.cdp_port == 0 {
            DEFAULT_ANTIGRAVITY_CDP_PORT
        } else {
            state.cdp_port
        };
        let desktop = discover_installation(
            AntigravityClientKind::Desktop,
            Some(&state.custom_desktop_path),
            cdp_port,
        );
        let ide = discover_installation(
            AntigravityClientKind::Ide,
            Some(&state.custom_ide_path),
            cdp_port,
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

        let desktop_conflict = desktop.running && !desktop.managed_cdp_ready;
        let ide_conflict = ide.running && !ide.managed_cdp_ready;
        let launch_conflict = desktop_conflict || ide_conflict;

        let targets = vec![
            LaunchTargetStatus {
                key: "desktop".to_string(),
                label_zh: "Antigravity 桌面版".to_string(),
                label_en: "Antigravity Desktop".to_string(),
                found: desktop.found,
                running: desktop.running,
                path: desktop.app_or_exe_path.clone(),
                version: desktop.version.clone(),
                pid: None,
                extra_badge: if desktop.proxy_injected {
                    Some("已注入隔离代理".to_string())
                } else {
                    None
                },
                custom_path_value: state.custom_desktop_path.clone(),
            },
            LaunchTargetStatus {
                key: "ide".to_string(),
                label_zh: "Antigravity IDE".to_string(),
                label_en: "Antigravity IDE".to_string(),
                found: ide.found,
                running: ide.running,
                path: ide.app_or_exe_path.clone(),
                version: ide.version.clone(),
                pid: None,
                extra_badge: if ide.proxy_injected {
                    Some("已注入隔离代理".to_string())
                } else {
                    None
                },
                custom_path_value: state.custom_ide_path.clone(),
            },
        ];

        let health_cards = vec![
            HealthCardItem {
                id: "ag-desktop".to_string(),
                title_zh: "Antigravity 桌面版".to_string(),
                title_en: "Antigravity Desktop".to_string(),
                detail: desktop
                    .app_or_exe_path
                    .unwrap_or_else(|| "未检测到 Antigravity.app".to_string()),
                status: if desktop.running {
                    "running".to_string()
                } else if desktop.found {
                    "found".to_string()
                } else {
                    "missing".to_string()
                },
            },
            HealthCardItem {
                id: "ag-ide".to_string(),
                title_zh: "Antigravity IDE".to_string(),
                title_en: "Antigravity IDE".to_string(),
                detail: ide
                    .app_or_exe_path
                    .unwrap_or_else(|| "未检测到 Antigravity IDE.app".to_string()),
                status: if ide.running {
                    "running".to_string()
                } else if ide.found {
                    "found".to_string()
                } else {
                    "missing".to_string()
                },
            },
            HealthCardItem {
                id: "ag-accounts".to_string(),
                title_zh: "Google / Antigravity 账号池".to_string(),
                title_en: "Antigravity Accounts".to_string(),
                detail: format!("已保存 {} 个账号", state.accounts.len()),
                status: if state.accounts.is_empty() {
                    "warn".to_string()
                } else {
                    "ok".to_string()
                },
            },
        ];

        HostClientDetection {
            found,
            running,
            version,
            path,
            extra_badge,
            targets,
            health_cards,
            launch_conflict,
            launch_conflict_note_zh: launch_conflict.then(|| {
                "检测到外部直接启动的 Antigravity 实例未携带受管参数，可在启动时一键清理并按隔离代理拉起。"
                    .to_string()
            }),
            launch_conflict_note_en: launch_conflict.then(|| {
                "Detected an unmanaged Antigravity instance; relaunch from Swivox to inject isolated proxy."
                    .to_string()
            }),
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
        purge_antigravity_local_data();
        Ok(())
    }

    fn collect_lamplighter_accounts(&self) -> Vec<PluginLamplighterAccount> {
        collect_ag_lamplighter_accounts()
    }

    fn cache_roots(&self) -> Vec<PluginCacheRootSpec> {
        collect_ag_cache_roots()
    }
}

fn purge_antigravity_local_data() {
    let state_path = swivox_core::paths::default_antigravity_state_path();
    if state_path.is_file() {
        let _ = std::fs::remove_file(&state_path);
    }
    let oauth_cache = swivox_core::paths::default_antigravity_oauth_clients_cache_path();
    if oauth_cache.is_file() {
        let _ = std::fs::remove_file(&oauth_cache);
    }
}

fn collect_ag_cache_roots() -> Vec<PluginCacheRootSpec> {
    let mut roots = Vec::new();
    for (prefix, title, base) in [
        ("ag-desktop", "Antigravity", desktop_user_data_dir()),
        ("ag-ide", "Antigravity IDE", ide_user_data_dir()),
    ] {
        for sub in ["Cache", "Code Cache", "GPUCache"] {
            roots.push(PluginCacheRootSpec {
                id: format!("{prefix}-{}", sub.to_ascii_lowercase().replace(' ', "-")),
                title: title.to_string(),
                path: base.join(sub),
                cleanable: true,
                note: format!("{title} Chromium 渲染与编译缓存（保留登录态与会话数据库）"),
            });
        }
    }
    roots
}

fn collect_ag_lamplighter_accounts() -> Vec<PluginLamplighterAccount> {
    let ag_state = load_antigravity_state();
    let mut out = Vec::new();
    for acc in &ag_state.accounts {
        if acc.disabled {
            continue;
        }
        // 点灯人凭据仅保留账号级显式代理覆盖，未覆盖时回落到 `antigravity_ignition` 专属点火代理
        let proxy_spec = antigravity::explicit_proxy_for_ag_account(Some(acc))
            .ok()
            .flatten();
        out.push(PluginLamplighterAccount {
            client_id: "antigravity".to_string(),
            account_key: format!("swivox_ag:{}", acc.id),
            provider: "antigravity".to_string(),
            email: acc.email.clone(),
            note_name: acc.label.clone().or_else(|| acc.name.clone()),
            source_kind: "plugin:antigravity".to_string(),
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

fn ag_tier_badge(tier: &str) -> (&'static str, &'static str) {
    match tier.trim().to_ascii_uppercase().as_str() {
        "ULTRA" => ("Google AI Ultra", "good"),
        "PRO" => ("Google AI Pro", "info"),
        "ENTERPRISE" | "TEAM" => ("Workspace / Cloud", "info"),
        _ => ("Free / Standard", "secondary"),
    }
}

fn map_ag_account_to_standard(view: &AntigravityAccountView) -> StandardAccountItem {
    let (tier_label, tier_tone) = ag_tier_badge(&view.subscription_tier);
    let mut extra_meta = Vec::new();
    if view.is_live_desktop {
        extra_meta.push("桌面版当前登录".to_string());
    }
    if view.is_live_ide {
        extra_meta.push("IDE 当前登录".to_string());
    }
    if let Some(ref fp) = view.device_profile {
        let short_mid: String = fp.machine_id.chars().take(12).collect();
        if !short_mid.is_empty() {
            extra_meta.push(format!("指纹: {short_mid}…"));
        }
    }

    let mut quota_groups = Vec::new();
    let mut quota_error = None;
    if let Some(ref q) = view.quota {
        quota_error = q.error.clone().or_else(|| q.forbidden_reason.clone());
        for grp in &q.groups {
            let mut wins = Vec::new();
            if let Some(p5) = grp.five_hour_percentage {
                wins.push(StandardQuotaWindowBar {
                    id: "five-hour".to_string(),
                    short_label: "5H".to_string(),
                    remaining_percent: p5,
                    reset_at: grp.five_hour_reset_time,
                    window_active: grp.five_hour_window_active,
                });
            }
            if let Some(p7) = grp.weekly_percentage {
                wins.push(StandardQuotaWindowBar {
                    id: "seven-day".to_string(),
                    short_label: "7D".to_string(),
                    remaining_percent: p7,
                    reset_at: grp.weekly_reset_time,
                    window_active: None,
                });
            }
            quota_groups.push(StandardQuotaGroupBar {
                group_id: grp.group_id.clone(),
                display_name: grp.display_name.clone(),
                windows: wins,
                extra_badges: Vec::new(),
                empty_hint_zh: None,
                empty_hint_en: None,
            });
        }
    }
    if quota_groups.is_empty() {
        quota_groups.push(StandardQuotaGroupBar {
            group_id: "cloudcode".to_string(),
            display_name: "Antigravity Cloud Code".to_string(),
            windows: Vec::new(),
            extra_badges: Vec::new(),
            empty_hint_zh: Some("点击右上角刷新按钮拉取 Gemini 与 Claude / GPT 5h / 7d 配额".to_string()),
            empty_hint_en: Some("Click Refresh to query Gemini and Claude / GPT 5h / 7d quotas.".to_string()),
        });
    }

    StandardAccountItem {
        id: view.id.clone(),
        email: view.email.clone(),
        name: view.name.clone(),
        label: view.label.clone(),
        tier_label: tier_label.to_string(),
        tier_tone: tier_tone.to_string(),
        needs_reauth: false,
        reauth_warning_zh: None,
        reauth_warning_en: None,
        oauth_client_key: view.oauth_client_key.clone(),
        project_id: view.project_id.clone(),
        extra_meta,
        proxy_mode: view.proxy_mode.clone(),
        egress_proxy_url: view.egress_proxy_url.clone(),
        disabled: view.disabled,
        disabled_reason: view.disabled_reason.clone(),
        quota_groups,
        quota_error,
    }
}

pub fn build_standard_antigravity_accounts_snapshot() -> StandardAccountsSnapshot {
    let snap = antigravity::build_antigravity_snapshot();
    let mut effective_proxy_by_target = BTreeMap::new();
    effective_proxy_by_target.insert(
        "desktop".to_string(),
        snap.effective_desktop_proxy
            .clone()
            .unwrap_or_else(|| "system (direct)".to_string()),
    );
    effective_proxy_by_target.insert(
        "ide".to_string(),
        snap.effective_ide_proxy
            .clone()
            .unwrap_or_else(|| "system (direct)".to_string()),
    );

    let mut custom_paths_by_target = BTreeMap::new();
    custom_paths_by_target.insert("desktop".to_string(), snap.custom_desktop_path.clone());
    custom_paths_by_target.insert("ide".to_string(), snap.custom_ide_path.clone());

    let mut fp_rows = Vec::new();
    let mut fp_rows_en = Vec::new();
    if let Some(ref prof) = snap.current_device_profile {
        fp_rows.push(("machineId".to_string(), prof.machine_id.clone()));
        fp_rows.push(("macMachineId".to_string(), prof.mac_machine_id.clone()));
        fp_rows.push(("devDeviceId".to_string(), prof.dev_device_id.clone()));
        fp_rows.push(("sqmId".to_string(), prof.sqm_id.clone()));
        fp_rows_en = fp_rows.clone();
    } else {
        fp_rows.push((
            "状态".to_string(),
            "尚未读取到 storage.json 指纹记录（首次切号或点击重生成时自动创建）".to_string(),
        ));
        fp_rows_en.push((
            "Status".to_string(),
            "No storage.json fingerprint found yet (created automatically on first switch or regeneration)".to_string(),
        ));
    }

    let mut fp_badges = Vec::new();
    let mut fp_badges_en = Vec::new();
    if snap.has_device_baseline {
        fp_badges.push(("原始基线已备份".to_string(), "good".to_string()));
        fp_badges_en.push(("Baseline Backed Up".to_string(), "good".to_string()));
    } else {
        fp_badges.push(("待备份基线".to_string(), "secondary".to_string()));
        fp_badges_en.push(("Baseline Pending".to_string(), "secondary".to_string()));
    }

    let mut fp_actions = vec![StandardCustomActionSpec {
        action_id: "regenerate_fingerprint".to_string(),
        label_zh: "随机重生成隔离指纹".to_string(),
        label_en: "Regenerate Isolated Fingerprint".to_string(),
        variant: "primary".to_string(),
        confirm_title_zh: None,
        confirm_title_en: None,
        confirm_body_zh: None,
        confirm_body_en: None,
    }];
    if snap.has_device_baseline {
        fp_actions.push(StandardCustomActionSpec {
            action_id: "restore_fingerprint_baseline".to_string(),
            label_zh: "恢复本机原始指纹基线".to_string(),
            label_en: "Restore Original Baseline".to_string(),
            variant: "outline".to_string(),
            confirm_title_zh: Some("恢复本机原始设备指纹？".to_string()),
            confirm_title_en: Some("Restore original device fingerprint?".to_string()),
            confirm_body_zh: Some(
                "将把 Antigravity storage.json 与 state.vscdb 恢复为首次备份的本机原始设备标识符。"
                    .to_string(),
            ),
            confirm_body_en: Some(
                "Restores storage.json and state.vscdb to your original backed-up machine identifiers."
                    .to_string(),
            ),
        });
    }

    let mut custom_cards = vec![StandardCustomCard {
        id: "antigravity-device-fingerprint".to_string(),
        title_zh: "设备指纹隔离保护（storage.json + state.vscdb）".to_string(),
        title_en: "Device Fingerprint Isolation (storage.json + state.vscdb)".to_string(),
        subtitle_zh: "为每个 Google 账号绑定独立的 machineId / macMachineId / devDeviceId / sqmId，切号时自动同步写入，降低多账号关联风控。".to_string(),
        subtitle_en: "Binds independent machineId / macMachineId / devDeviceId / sqmId per Google account on switch.".to_string(),
        badges: fp_badges,
        badges_en: fp_badges_en,
        info_rows: fp_rows,
        info_rows_en: fp_rows_en,
        actions: fp_actions,
    }];

    if (snap.desktop_install.running && !snap.desktop_install.managed_cdp_ready)
        || (snap.ide_install.running && !snap.ide_install.managed_cdp_ready)
    {
        let mut conflict_actions = Vec::new();
        if snap.desktop_install.running && !snap.desktop_install.managed_cdp_ready {
            conflict_actions.push(StandardCustomActionSpec {
                action_id: "clean_relaunch_desktop".to_string(),
                label_zh: "清理冲突并受管重启桌面版".to_string(),
                label_en: "Clean & Relaunch Desktop".to_string(),
                variant: "primary".to_string(),
                confirm_title_zh: None,
                confirm_title_en: None,
                confirm_body_zh: None,
                confirm_body_en: None,
            });
        }
        if snap.ide_install.running && !snap.ide_install.managed_cdp_ready {
            conflict_actions.push(StandardCustomActionSpec {
                action_id: "clean_relaunch_ide".to_string(),
                label_zh: "清理冲突并受管重启 IDE".to_string(),
                label_en: "Clean & Relaunch IDE".to_string(),
                variant: "outline".to_string(),
                confirm_title_zh: None,
                confirm_title_en: None,
                confirm_body_zh: None,
                confirm_body_en: None,
            });
        }
        custom_cards.insert(
            0,
            StandardCustomCard {
                id: "antigravity-launch-conflict".to_string(),
                title_zh: "检测到非受管启动的客户端进程".to_string(),
                title_en: "Unmanaged Client Process Detected".to_string(),
                subtitle_zh: "当前运行中的实例由系统外部直接拉起，未注入免 TUN 隔离代理参数；点击下方按钮可一键清理并以受管隔离代理重启。".to_string(),
                subtitle_en: "The running instance was launched outside Swivox without isolated proxy flags.".to_string(),
                badges: vec![("代理未接管".to_string(), "warn".to_string())],
                badges_en: vec![("Unmanaged Proxy".to_string(), "warn".to_string())],
                info_rows: Vec::new(),
                info_rows_en: Vec::new(),
                actions: conflict_actions,
            },
        );
    }

    let active_id = snap.active_account_id.clone().or_else(|| {
        snap.accounts
            .iter()
            .find(|a| a.is_active)
            .map(|a| a.id.clone())
    });

    StandardAccountsSnapshot {
        active_account_id: active_id,
        accounts: snap
            .accounts
            .iter()
            .map(map_ag_account_to_standard)
            .collect(),
        launch_proxy_mode: snap.launch_proxy_mode,
        launch_proxy_url: snap.launch_proxy_url,
        effective_proxy_by_target,
        custom_paths_by_target,
        custom_cards,
    }
}

fn map_ag_quota_to_lamplighter_groups(
    q: &AntigravityQuotaSnapshot,
) -> Vec<StandardLamplighterQuotaGroup> {
    let mut out = Vec::new();
    for grp in &q.groups {
        let mut wins = Vec::new();
        if let Some(p5) = grp.five_hour_percentage {
            wins.push(StandardLamplighterWindow {
                id: "five-hour".to_string(),
                short_label: "5h".to_string(),
                display_label: "5 小时".to_string(),
                is_five_hour: true,
                remaining_percent: p5.clamp(0.0, 100.0),
                reset_at: grp.five_hour_reset_time,
                window_active: grp.five_hour_window_active,
            });
        }
        if let Some(p7) = grp.weekly_percentage {
            wins.push(StandardLamplighterWindow {
                id: "seven-day".to_string(),
                short_label: "7d".to_string(),
                display_label: "7 天".to_string(),
                is_five_hour: false,
                remaining_percent: p7.clamp(0.0, 100.0),
                reset_at: grp.weekly_reset_time,
                window_active: None,
            });
        }
        out.push(StandardLamplighterQuotaGroup {
            raw_group_key: format!("antigravity:{}", grp.group_id),
            source_label: grp.display_name.clone(),
            windows: wins,
            detected_plan: q.raw_tier_id.clone().or_else(|| {
                (!q.subscription_tier.trim().is_empty()).then(|| q.subscription_tier.clone())
            }),
            fetched_at: q.updated_at,
        });
    }
    out
}

fn map_raw_groups_to_standard(groups: Vec<RawQuotaGroup>) -> Vec<StandardLamplighterQuotaGroup> {
    groups
        .into_iter()
        .map(|g| StandardLamplighterQuotaGroup {
            raw_group_key: g.raw_group_key,
            source_label: g.source_label,
            windows: g
                .windows
                .into_iter()
                .map(|w| StandardLamplighterWindow {
                    id: w.id,
                    short_label: w.short_label,
                    display_label: w.display_label,
                    is_five_hour: w.is_five_hour,
                    remaining_percent: w.remaining_percent,
                    reset_at: w.reset_at,
                    window_active: w.window_active,
                })
                .collect(),
            detected_plan: g.detected_plan,
            fetched_at: Utc::now().timestamp(),
        })
        .collect()
}

fn antigravity_lifecycle_op_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn translate_ag_core_message_en(zh: &str) -> String {
    match zh {
        "已聚焦运行中的受管 Antigravity 实例。" => {
            return "Focused the running managed Antigravity instance.".to_string();
        }
        "已启动 Antigravity（免 TUN 代理与本地 CDP 增强已就绪）。" => {
            return "Launched Antigravity (isolated proxy and local CDP enhance ready).".to_string();
        }
        _ => {}
    }
    if let Some(rest) = zh.strip_prefix("已将 ") {
        if let Some(email) = rest.strip_suffix(" 写入本机 Antigravity 凭据与设备指纹（重启客户端后生效）。")
        {
            return format!(
                "Wrote {email} to local Antigravity credentials & device fingerprint (takes effect after restart)."
            );
        }
        if let Some(email) =
            rest.strip_suffix(" 写入本机 Antigravity 凭据与设备指纹，下次启动立即生效。")
        {
            return format!(
                "Wrote {email} to local Antigravity credentials & device fingerprint (effective on next launch)."
            );
        }
    }
    if let Some(rest) = zh.strip_prefix("已无感热切换至 ")
        && let Some(email) =
            rest.strip_suffix("（主窗口保持运行，语言服务已重载新凭据）。")
    {
        return format!(
            "Hot-switched to {email} (window kept open, language server reloaded with new credentials)."
        );
    }
    if let Some(rest) = zh.strip_prefix("已切换至 ") {
        if let Some(email) = rest.strip_suffix(" 并启动/重启 Antigravity IDE 生效。") {
            return format!("Switched to {email} and launched/restarted Antigravity IDE.");
        }
        if let Some(email) = rest.strip_suffix(" 并重启 Antigravity 桌面版生效。") {
            return format!("Switched to {email} and restarted Antigravity Desktop.");
        }
        if let Some(email) = rest.strip_suffix(" 并拉起 Antigravity 桌面版生效。") {
            return format!("Switched to {email} and launched Antigravity Desktop.");
        }
    }
    zh.to_string()
}

pub struct AntigravityStdioRpcHandler;

#[async_trait]
impl StdioPluginHandler for AntigravityStdioRpcHandler {
    async fn handle(
        &self,
        method: &str,
        params: Value,
        ctx: &PluginRuntimeContext,
    ) -> anyhow::Result<Value> {
        let provider = AntigravityProviderPlugin;

        match method {
            "host.detect" => Ok(serde_json::to_value(provider.detect_host_installation())?),
            "host.runtime_summary" => Ok(serde_json::to_value(provider.runtime_summary())?),
            "host.cache_roots" => Ok(serde_json::to_value(provider.cache_roots())?),
            "host.launch" => {
                let _op_guard = antigravity_lifecycle_op_lock().lock().await;
                let target_raw = params
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let restart = params
                    .get("restartIfRunning")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let clean_conflict = params
                    .get("cleanConflict")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    || restart;
                let state = load_antigravity_state();
                let kind = match target_raw.trim().to_ascii_lowercase().as_str() {
                    "ide" | "antigravity_ide" => AntigravityClientKind::Ide,
                    "desktop" | "antigravity_desktop" => AntigravityClientKind::Desktop,
                    _ => state.preferred_target,
                };
                let out = tokio::task::spawn_blocking(move || {
                    antigravity::launch_antigravity_instance(
                        kind,
                        Some(&state.custom_desktop_path),
                        Some(&state.custom_ide_path),
                        &state.launch_proxy_mode,
                        &state.launch_proxy_url,
                        state.cdp_port,
                        clean_conflict,
                    )
                })
                .await??;
                if out.conflict {
                    bail!("{}", out.message);
                }
                let msg_en = translate_ag_core_message_en(&out.message);
                Ok(serde_json::to_value(StandardLaunchOutcome {
                    restarted: restart,
                    proxy_applied: out
                        .effective_proxy
                        .as_deref()
                        .map(swivox_core::network_proxies::redact_proxy_url_for_display),
                    message_zh: out.message,
                    message_en: msg_en,
                })?)
            }
            "host.stop" => {
                let _op_guard = antigravity_lifecycle_op_lock().lock().await;
                let target_raw = params
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_lowercase();
                let (msg_zh, msg_en) = match target_raw.as_str() {
                    "ide" | "antigravity_ide" => {
                        tokio::task::spawn_blocking(|| antigravity::stop_antigravity_target(true))
                            .await??;
                        (
                            "已停止 Antigravity IDE。".to_string(),
                            "Stopped Antigravity IDE.".to_string(),
                        )
                    }
                    "desktop" | "antigravity_desktop" => {
                        tokio::task::spawn_blocking(|| antigravity::stop_antigravity_target(false))
                            .await??;
                        (
                            "已停止 Antigravity 桌面版。".to_string(),
                            "Stopped Antigravity Desktop.".to_string(),
                        )
                    }
                    _ => {
                        tokio::task::spawn_blocking(|| {
                            let _ = antigravity::stop_antigravity_target(false);
                            let _ = antigravity::stop_antigravity_target(true);
                        })
                        .await?;
                        (
                            "已停止 Antigravity 客户端进程。".to_string(),
                            "Stopped Antigravity client processes.".to_string(),
                        )
                    }
                };
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: msg_zh,
                    message_en: msg_en,
                    accounts_snapshot: Some(build_standard_antigravity_accounts_snapshot()),
                    detect: Some(provider.detect_host_installation()),
                })?)
            }
            "lifecycle.purge_data" => {
                purge_antigravity_local_data();
                if !ctx.swivox_dir.as_os_str().is_empty() {
                    let p1 = ctx.swivox_dir.join("antigravity-accounts.json");
                    if p1.is_file() {
                        let _ = std::fs::remove_file(&p1);
                    }
                    let p2 = ctx.swivox_dir.join("antigravity-oauth-clients.json");
                    if p2.is_file() {
                        let _ = std::fs::remove_file(&p2);
                    }
                }
                Ok(json!({ "purged": true }))
            }
            "accounts.snapshot" => Ok(serde_json::to_value(
                build_standard_antigravity_accounts_snapshot(),
            )?),
            "accounts.oauth_start" => {
                let client_key = params.get("clientKey").and_then(Value::as_str);
                let reauth_id = params.get("reauthAccountId").and_then(Value::as_str);
                let login_hint = reauth_id.and_then(|id| {
                    load_antigravity_state()
                        .accounts
                        .into_iter()
                        .find(|a| a.id == id)
                        .map(|a| a.email)
                });
                let sess = antigravity::start_oauth_login_with_hint(
                    client_key,
                    login_hint.as_deref(),
                )
                .await?;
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
                let state = load_antigravity_state();
                let target_acc = target_id
                    .and_then(|id| state.accounts.iter().find(|a| a.id == id))
                    .cloned();
                let proxy =
                    antigravity::effective_proxy_for_ag_account(target_acc.as_ref(), &state)
                        .ok()
                        .flatten();
                let (tokens, user) =
                    antigravity::wait_for_oauth_callback(login_id, proxy.as_deref()).await?;
                let name = user.display_name();
                antigravity::upsert_account_from_tokens(antigravity::AntigravityUpsertTokenInput {
                    email: user.email.clone(),
                    name,
                    access_token: tokens.access_token,
                    refresh_token: tokens.refresh_token,
                    expiry_timestamp: tokens.expiry_timestamp,
                    id_token: tokens.id_token,
                    client_key: tokens.client_key,
                    project_id_hint: target_acc
                        .as_ref()
                        .filter(|a| a.email.eq_ignore_ascii_case(&user.email))
                        .and_then(|a| a.token.project_id.clone()),
                    is_gcp_tos: false,
                })
                .await?;
                let (msg_zh, msg_en) = match target_acc.as_ref() {
                    Some(exp) if user.email.eq_ignore_ascii_case(&exp.email) => (
                        format!("已重新授权 Antigravity 账号：{}，令牌与配额已更新。", user.email),
                        format!("Re-authorized Antigravity account: {}.", user.email),
                    ),
                    Some(exp) => (
                        format!(
                            "已完成授权「{}」（与原目标账号「{}」不同，已按实际授权邮箱保存/更新）。",
                            user.email, exp.email
                        ),
                        format!("Authorized {} (updated by actual Google email).", user.email),
                    ),
                    None => (
                        format!("已成功添加 Antigravity 账号：{}", user.email),
                        format!("Added Antigravity account: {}", user.email),
                    ),
                };
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: msg_zh,
                    message_en: msg_en,
                    accounts_snapshot: Some(build_standard_antigravity_accounts_snapshot()),
                    detect: Some(provider.detect_host_installation()),
                })?)
            }
            "accounts.oauth_manual" => {
                let raw_input = params
                    .get("rawInput")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let target_id = params.get("targetAccountId").and_then(Value::as_str);
                let state = load_antigravity_state();
                let target_acc = target_id
                    .and_then(|id| state.accounts.iter().find(|a| a.id == id))
                    .cloned();
                let proxy =
                    antigravity::effective_proxy_for_ag_account(target_acc.as_ref(), &state)
                        .ok()
                        .flatten();
                let (tokens, user) =
                    antigravity::complete_manual_oauth_callback(raw_input, proxy.as_deref())
                        .await?;
                let name = user.display_name();
                antigravity::upsert_account_from_tokens(antigravity::AntigravityUpsertTokenInput {
                    email: user.email.clone(),
                    name,
                    access_token: tokens.access_token,
                    refresh_token: tokens.refresh_token,
                    expiry_timestamp: tokens.expiry_timestamp,
                    id_token: tokens.id_token,
                    client_key: tokens.client_key,
                    project_id_hint: target_acc
                        .as_ref()
                        .filter(|a| a.email.eq_ignore_ascii_case(&user.email))
                        .and_then(|a| a.token.project_id.clone()),
                    is_gcp_tos: false,
                })
                .await?;
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: format!("已验证回调并保存 Antigravity 账号：{}", user.email),
                    message_en: format!("Verified callback and saved account: {}", user.email),
                    accounts_snapshot: Some(build_standard_antigravity_accounts_snapshot()),
                    detect: Some(provider.detect_host_installation()),
                })?)
            }
            "accounts.oauth_cancel" => {
                antigravity::cancel_pending_oauth_session();
                Ok(json!({ "cancelled": true }))
            }
            "accounts.import_local" => {
                let count = antigravity::scan_and_import_local_accounts().await?;
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: format!("已从本机导入 {count} 个 Antigravity 账号。"),
                    message_en: format!("Imported {count} local Antigravity account(s)."),
                    accounts_snapshot: Some(build_standard_antigravity_accounts_snapshot()),
                    detect: None,
                })?)
            }
            "accounts.import_tokens" => {
                let raw_text = params
                    .get("rawText")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let count = antigravity::import_accounts_from_text(raw_text).await?;
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: format!("已成功导入 {count} 个 Antigravity 账号。"),
                    message_en: format!("Imported {count} Antigravity account(s)."),
                    accounts_snapshot: Some(build_standard_antigravity_accounts_snapshot()),
                    detect: None,
                })?)
            }
            "accounts.export" => {
                let ids: Option<Vec<String>> = params
                    .get("accountIds")
                    .and_then(|v| serde_json::from_value(v.clone()).ok());
                let json_str = antigravity::export_accounts_json(ids.as_deref())?;
                let count = serde_json::from_str::<Value>(&json_str)
                    .ok()
                    .and_then(|v| v.as_array().map(Vec::len))
                    .unwrap_or(1);
                if let Some(fp) = params
                    .get("filePath")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                {
                    swivox_core::settings::atomic_write_private(Path::new(fp), json_str.as_bytes())?;
                    Ok(serde_json::to_value(StandardExportResult {
                        json: String::new(),
                        count,
                    })?)
                } else {
                    Ok(serde_json::to_value(StandardExportResult {
                        json: json_str,
                        count,
                    })?)
                }
            }
            "accounts.switch" => {
                let _op_guard = antigravity_lifecycle_op_lock().lock().await;
                let account_id = params
                    .get("accountId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let raw_mode = params
                    .get("mode")
                    .and_then(Value::as_str)
                    .unwrap_or("hot_switch");
                let mapped_mode = match raw_mode {
                    "restart_all" | "desktop_restart" => "desktop_restart",
                    "ide_restart" | "ide" => "ide_restart",
                    "write_only" | "only" => "write_only",
                    _ => "desktop_hot",
                };
                let msg =
                    antigravity::switch_active_account_with_mode(account_id, mapped_mode).await?;
                let msg_en = translate_ag_core_message_en(&msg);
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: msg,
                    message_en: msg_en,
                    accounts_snapshot: Some(build_standard_antigravity_accounts_snapshot()),
                    detect: Some(provider.detect_host_installation()),
                })?)
            }
            "accounts.refresh_quota" => {
                let account_id = params
                    .get("accountId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                antigravity::refresh_account_quota(account_id).await?;
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: "已刷新 Antigravity 账号配额。".to_string(),
                    message_en: "Refreshed Antigravity account quota.".to_string(),
                    accounts_snapshot: Some(build_standard_antigravity_accounts_snapshot()),
                    detect: None,
                })?)
            }
            "accounts.refresh_all_quotas" => {
                let (ok_cnt, fail_cnt) = antigravity::refresh_all_account_quotas().await;
                let (msg_zh, msg_en) = if fail_cnt == 0 {
                    (
                        format!("已刷新全部 {ok_cnt} 个 Antigravity 账号配额。"),
                        format!("Refreshed all {ok_cnt} Antigravity account quotas."),
                    )
                } else {
                    (
                        format!("配额刷新完成：成功 {ok_cnt} 个，失败 {fail_cnt} 个。"),
                        format!("Quota refresh complete: {ok_cnt} succeeded, {fail_cnt} failed."),
                    )
                };
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: msg_zh,
                    message_en: msg_en,
                    accounts_snapshot: Some(build_standard_antigravity_accounts_snapshot()),
                    detect: None,
                })?)
            }
            "accounts.update" => {
                let account_id = params
                    .get("accountId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let label = params
                    .get("label")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .or_else(|| Some(String::new()));
                let proxy_mode = params
                    .get("proxyMode")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let egress_url = params
                    .get("egressProxyUrl")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .or_else(|| Some(String::new()));
                let disabled_opt = params.get("disabled").and_then(Value::as_bool);
                antigravity::update_account_metadata(account_id, label, proxy_mode, egress_url)?;
                if let Some(dis) = disabled_opt {
                    let _ = antigravity::update_antigravity_state(|st| {
                        if let Some(a) = st.accounts.iter_mut().find(|a| a.id == account_id) {
                            a.disabled = dis;
                        }
                    });
                }
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: "已更新 Antigravity 账号设置。".to_string(),
                    message_en: "Updated Antigravity account settings.".to_string(),
                    accounts_snapshot: Some(build_standard_antigravity_accounts_snapshot()),
                    detect: None,
                })?)
            }
            "accounts.delete" => {
                let account_id = params
                    .get("accountId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                antigravity::delete_account(account_id)?;
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: "已删除 Antigravity 账号。".to_string(),
                    message_en: "Deleted Antigravity account.".to_string(),
                    accounts_snapshot: Some(build_standard_antigravity_accounts_snapshot()),
                    detect: None,
                })?)
            }
            "enhance.save_settings" => {
                let proxy_mode = params
                    .get("launchProxyMode")
                    .and_then(Value::as_str)
                    .unwrap_or("inherit");
                let proxy_url = params
                    .get("launchProxyUrl")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let paths_map = params.get("customPathsByTarget");
                let desktop_path = paths_map
                    .and_then(|m| m.get("desktop"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let ide_path = paths_map
                    .and_then(|m| m.get("ide"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                antigravity::update_antigravity_state(|state| {
                    state.custom_desktop_path = desktop_path.trim().to_string();
                    state.custom_ide_path = ide_path.trim().to_string();
                    state.launch_proxy_mode = match proxy_mode.trim() {
                        "direct" => "direct".to_string(),
                        "custom" => "custom".to_string(),
                        m if m.starts_with("node:") => m.to_string(),
                        _ => "inherit".to_string(),
                    };
                    state.launch_proxy_url = proxy_url.trim().to_string();
                })?;
                Ok(serde_json::to_value(StandardActionResult {
                    message_zh: "已保存 Antigravity 启动路径与免 TUN 代理设置。".to_string(),
                    message_en: "Saved Antigravity launch paths and proxy settings.".to_string(),
                    accounts_snapshot: Some(build_standard_antigravity_accounts_snapshot()),
                    detect: Some(provider.detect_host_installation()),
                })?)
            }
            "custom.invoke" => {
                let action_id = params
                    .get("actionId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let account_id = params.get("accountId").and_then(Value::as_str);
                match action_id {
                    "regenerate_fingerprint" => {
                        antigravity::regenerate_and_apply_device_profile(account_id)?;
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: "已生成并应用新的隔离设备指纹。".to_string(),
                            message_en: "Generated and applied new isolated device fingerprint."
                                .to_string(),
                            accounts_snapshot: Some(build_standard_antigravity_accounts_snapshot()),
                            detect: None,
                        })?)
                    }
                    "restore_fingerprint_baseline" => {
                        antigravity::restore_original_device_baseline()?;
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: "已恢复本机原始设备指纹基线。".to_string(),
                            message_en: "Restored original machine device fingerprint baseline."
                                .to_string(),
                            accounts_snapshot: Some(build_standard_antigravity_accounts_snapshot()),
                            detect: None,
                        })?)
                    }
                    "clean_relaunch_desktop" | "clean_relaunch_ide" => {
                        let _op_guard = antigravity_lifecycle_op_lock().lock().await;
                        let kind = if action_id == "clean_relaunch_ide" {
                            AntigravityClientKind::Ide
                        } else {
                            AntigravityClientKind::Desktop
                        };
                        let state = load_antigravity_state();
                        let out = tokio::task::spawn_blocking(move || {
                            antigravity::launch_antigravity_instance(
                                kind,
                                Some(&state.custom_desktop_path),
                                Some(&state.custom_ide_path),
                                &state.launch_proxy_mode,
                                &state.launch_proxy_url,
                                state.cdp_port,
                                true,
                            )
                        })
                        .await??;
                        let msg_en = translate_ag_core_message_en(&out.message);
                        Ok(serde_json::to_value(StandardActionResult {
                            message_zh: out.message,
                            message_en: msg_en,
                            accounts_snapshot: Some(build_standard_antigravity_accounts_snapshot()),
                            detect: Some(provider.detect_host_installation()),
                        })?)
                    }
                    other => bail!("未知的 Antigravity 自定义动作: {other}"),
                }
            }
            "lamplighter.accounts" => Ok(serde_json::to_value(collect_ag_lamplighter_accounts())?),
            "lamplighter.refresh_token" => {
                let raw_id = params
                    .get("rawAccountId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let force = params.get("force").and_then(Value::as_bool).unwrap_or(false);
                let proxy = params.get("proxyOverride").and_then(Value::as_str);
                let state = load_antigravity_state();
                let Some(acc) = state.accounts.iter().find(|a| a.id == raw_id).cloned() else {
                    return Ok(Value::Null);
                };
                let now = Utc::now().timestamp();
                if !force
                    && !acc.token.access_token.trim().is_empty()
                    && acc.token.expiry_timestamp > now + antigravity::TOKEN_REFRESH_SKEW_SECONDS
                {
                    return Ok(Value::String(acc.token.access_token));
                }
                let eff_proxy = proxy
                    .map(ToString::to_string)
                    .or_else(|| {
                        antigravity::effective_proxy_for_ag_account(Some(&acc), &state)
                            .ok()
                            .flatten()
                    });
                let refreshed = antigravity::refresh_google_access_token(
                    &acc.token.refresh_token,
                    Some(&acc.token.oauth_client_key),
                    eff_proxy.as_deref(),
                )
                .await?;
                let new_tok = refreshed.access_token.clone();
                let new_exp = refreshed.expiry_timestamp;
                let _ = antigravity::update_antigravity_state(|st| {
                    if let Some(slot) = st.accounts.iter_mut().find(|a| a.id == raw_id) {
                        slot.token.access_token = refreshed.access_token;
                        slot.token.expiry_timestamp = new_exp;
                        if let Some(id_tok) = refreshed.id_token {
                            slot.token.id_token = Some(id_tok);
                        }
                    }
                });
                Ok(Value::String(new_tok))
            }
            "lamplighter.fetch_quota" => {
                let raw_id = params
                    .get("rawAccountId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let access_token = params
                    .get("accessToken")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let proxy = params.get("proxyOverride").and_then(Value::as_str);
                let state = load_antigravity_state();
                let project_hint = state
                    .accounts
                    .iter()
                    .find(|a| a.id == raw_id)
                    .and_then(|a| a.token.project_id.clone());
                let eff_proxy = proxy.map(ToString::to_string).or_else(|| {
                    let acc = state.accounts.iter().find(|a| a.id == raw_id);
                    antigravity::effective_proxy_for_ag_account(acc, &state)
                        .ok()
                        .flatten()
                });
                let snap = antigravity::fetch_antigravity_quota(
                    access_token,
                    project_hint.as_deref(),
                    eff_proxy.as_deref(),
                )
                .await?;
                if snap.is_forbidden || snap.validation_blocked {
                    bail!(
                        "{}",
                        snap.error
                            .unwrap_or_else(|| "Antigravity 账号访问受限 (403)".to_string())
                    );
                }
                if snap.groups.is_empty() {
                    bail!("Antigravity 配额接口未返回任何有效额度组");
                }
                let _ = antigravity::update_antigravity_state(|st| {
                    if let Some(slot) = st.accounts.iter_mut().find(|a| a.id == raw_id) {
                        if slot.token.project_id.is_none()
                            && let Some(ref pid) = snap.project_id
                        {
                            slot.token.project_id = Some(pid.clone());
                        }
                        let mut saved = snap.clone();
                        if let Some(prev) = slot.quota.as_ref() {
                            if saved.subscription_tier.trim().is_empty()
                                && !prev.subscription_tier.trim().is_empty()
                            {
                                saved.subscription_tier = prev.subscription_tier.clone();
                            }
                            if saved.raw_tier_id.is_none() && prev.raw_tier_id.is_some() {
                                saved.raw_tier_id = prev.raw_tier_id.clone();
                            }
                        }
                        slot.quota = Some(saved);
                    }
                });
                Ok(serde_json::to_value(map_ag_quota_to_lamplighter_groups(
                    &snap,
                ))?)
            }
            "lamplighter.ignite" => {
                let raw_id = params
                    .get("rawAccountId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let group_key = params
                    .get("groupKey")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let group_label = params
                    .get("groupLabel")
                    .and_then(Value::as_str)
                    .unwrap_or("Gemini");
                let preferred_model = params.get("preferredModel").and_then(Value::as_str);
                let proxy_override = params
                    .get("proxyOverride")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);

                let state = load_antigravity_state();
                let acc = state
                    .accounts
                    .iter()
                    .find(|a| a.id == raw_id)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("未找到 Antigravity 账号: {raw_id}"))?;
                let proxy_spec = proxy_override.or_else(|| {
                    antigravity::effective_proxy_for_ag_account(Some(&acc), &state)
                        .ok()
                        .flatten()
                });
                let mut cred = UnifiedCredential {
                    client_id: "antigravity".to_string(),
                    account_key: format!("swivox_ag:{}", acc.id),
                    provider: "antigravity".to_string(),
                    email: acc.email,
                    note_name: acc.label.or(acc.name),
                    // 使用内建 `swivox_ag` 标记在独立插件子进程内直接执行 Cloud Code 流式点火，避免递归重入 RPC
                    source_kind: "swivox_ag".to_string(),
                    plugin_id: None,
                    raw_account_id: acc.id,
                    access_token: acc.token.access_token,
                    refresh_token: Some(acc.token.refresh_token),
                    chatgpt_account_id: None,
                    google_project_id: acc.token.project_id,
                    proxy_spec,
                    cached_plan: acc.quota.and_then(|q| q.raw_tier_id),
                };
                let cfg: LamplighterConfig = ll_store::load_config();
                let res = execute_ignition_once(
                    &cfg,
                    &mut cred,
                    group_key,
                    group_label,
                    preferred_model,
                )
                .await?;
                Ok(serde_json::to_value(StandardLamplighterIgniteResult {
                    model_used: res.model_used,
                    confirmed_reset_at: res.confirmed_reset_at,
                    refreshed_groups: map_raw_groups_to_standard(res.refreshed_groups),
                })?)
            }
            other => bail!("Antigravity 插件不支持的 RPC 方法: {other}"),
        }
    }
}
