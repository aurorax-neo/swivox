//! Lamplighter（点灯人）核心协调引擎：已支持客户端（Codex / Antigravity）额度监控、5h 窗口自动点火、趋势曲线、Bark/Webhook 提醒与本地 `/mcp` 服务。

pub mod config;
pub mod ignite;
pub mod mcp;
pub mod notify;
pub mod providers;
pub mod store;

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};

pub use config::{
    DEFAULT_LAMPLIGHTER_MCP_LISTEN, ISOLATED_CLIENT_IDS, IgnitionConfig, LamplighterConfig,
    ProviderRuleConfig, WebhookConfig, WindowModes, active_isolated_client_ids,
    canonical_provider_id, client_id_for_credential_source, generate_mcp_bearer_key,
    is_google_cloudcode_provider, normalize_client_id, plan_display_and_default_weight,
    provider_display_title, provider_supports_ignition, proxy_client_key_for_lamplighter_client,
};
pub use store::{HistorySamplePoint, HistorySeries, LamplighterEventRecord};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitoredGroupView {
    pub client_id: String,
    pub group_key: String,
    pub account_key: String,
    pub provider: String,
    pub account_email: String,
    pub source_kind: String,
    pub display_label: String,
    pub group_title: String,
    pub plan_name: String,
    pub weight: f64,
    pub custom_weight: bool,
    pub effective_proxy: String,
    pub windows: Vec<providers::QuotaWindowReading>,
    pub ignite_supported: bool,
    pub ignite_enabled: bool,
    pub seven_day_exhausted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_ignition_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ignition_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ignition_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_reason: Option<String>,
    pub last_updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LamplighterSnapshot {
    pub config: LamplighterConfig,
    pub groups: Vec<MonitoredGroupView>,
    pub history_series: Vec<HistorySeries>,
    pub events: Vec<LamplighterEventRecord>,
    pub client_effective_proxies: BTreeMap<String, String>,
    pub last_poll_at: i64,
    pub next_poll_at: i64,
}

#[derive(Default)]
struct RuntimeCache {
    groups_by_client: BTreeMap<String, Vec<MonitoredGroupView>>,
    last_poll_by_client: BTreeMap<String, i64>,
    next_poll_by_client: BTreeMap<String, i64>,
    last_passive_at: BTreeMap<String, i64>,
    last_active_at: BTreeMap<String, i64>,
}

static RUNTIME_CACHE: OnceLock<Mutex<RuntimeCache>> = OnceLock::new();
static ENGINE_STARTED: OnceLock<Mutex<bool>> = OnceLock::new();

fn runtime_cache() -> &'static Mutex<RuntimeCache> {
    RUNTIME_CACHE.get_or_init(|| Mutex::new(RuntimeCache::default()))
}

fn severity_for_remaining(cfg: &LamplighterConfig, remaining: f64) -> u8 {
    if remaining <= 0.01 {
        4
    } else if remaining <= cfg.critical_threshold {
        3
    } else if remaining <= cfg.low_threshold {
        2
    } else if remaining <= cfg.notice_threshold {
        1
    } else {
        0
    }
}

fn describe_cred_effective_proxy(cred: &providers::UnifiedCredential) -> String {
    match providers::resolve_effective_ignition_proxy_spec(cred) {
        Some(s) => s,
        None => "system (direct)".to_string(),
    }
}

fn build_client_effective_proxies() -> BTreeMap<String, String> {
    let snap = crate::network_proxies::get_network_proxy_snapshot();
    let mut map = BTreeMap::new();
    map.insert("codex".to_string(), snap.effective_codex_ignition);
    map.insert(
        "antigravity".to_string(),
        snap.effective_antigravity_ignition,
    );
    map.insert(
        "antigravity_desktop".to_string(),
        snap.effective_antigravity_desktop,
    );
    map.insert(
        "antigravity_ide".to_string(),
        snap.effective_antigravity_ide,
    );
    map.insert("gemini".to_string(), snap.effective_gemini_ignition);
    map.insert("gemini_app".to_string(), snap.effective_gemini_app);
    for cid in active_isolated_client_ids() {
        map.entry(cid)
            .or_insert_with(|| snap.effective_app_self.clone());
    }
    map
}

/// 根据客户端隔离范围组装即时可读的 `LamplighterSnapshot`（`client_filter = Some("codex" | "antigravity" | "gemini")` 仅返回对应已启用客户端物理隔离的数据）。
pub fn get_lamplighter_snapshot_for_client(
    client_filter: Option<&str>,
    history_hours: u64,
) -> LamplighterSnapshot {
    let cfg = store::load_config();
    let now = Utc::now().timestamp();
    let active_clients = active_isolated_client_ids();
    let target_clients: Vec<String> = match client_filter.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let norm = normalize_client_id(raw);
            if active_clients.contains(&norm) {
                vec![norm]
            } else {
                Vec::new()
            }
        }
        None => active_clients,
    };

    let all_creds = providers::collect_unified_credentials(&cfg);
    let mut groups: Vec<MonitoredGroupView> = Vec::new();
    let mut label_map: BTreeMap<String, (String, String, f64)> = BTreeMap::new();
    let mut max_last_poll = 0i64;
    let mut min_next_poll = i64::MAX;

    for cid in &target_clients {
        let client_state = store::load_client_state(cid);
        let cached_for_client = runtime_cache()
            .lock()
            .ok()
            .map(|c| {
                (
                    c.groups_by_client.get(cid.as_str()).cloned().unwrap_or_default(),
                    c.last_poll_by_client.get(cid.as_str()).copied().unwrap_or(0),
                    c.next_poll_by_client.get(cid.as_str()).copied().unwrap_or(0),
                )
            })
            .unwrap_or_default();

        max_last_poll = max_last_poll.max(cached_for_client.1);
        if cached_for_client.2 > now {
            min_next_poll = min_next_poll.min(cached_for_client.2);
        }

        if !cached_for_client.0.is_empty() {
            for mut g in cached_for_client.0 {
                // 实时刷新每个账号当前解析出的点火代理描述，便于修改代理后立即反映
                if let Some((cred, _)) = all_creds.iter().find(|(c, _)| c.account_key == g.account_key) {
                    g.effective_proxy = describe_cred_effective_proxy(cred);
                }
                label_map.insert(
                    g.group_key.clone(),
                    (g.provider.clone(), g.display_label.clone(), g.weight),
                );
                groups.push(g);
            }
            continue;
        }

        // 若该客户端尚未完成首轮网络轮询，利用其专属 state.json 与 Swivox 本地缓存即时渲染卡片
        for (cred, disp_label) in all_creds.iter().filter(|(c, _)| c.client_id == *cid) {
            let cached_plan = client_state
                .plans
                .get(&cred.account_key)
                .map(|p| p.plan.clone())
                .or_else(|| cred.cached_plan.clone());
            let (plan_name, weight, custom_weight) = providers::resolve_account_plan_and_weight(
                &cfg,
                &cred.account_key,
                &cred.provider,
                cached_plan.as_deref(),
            );
            let effective_proxy = describe_cred_effective_proxy(cred);
            let rule = cfg.provider_rule(&cred.provider);
            let gkey = format!("{}:{}:{}:main", cred.provider, cred.account_key, cred.provider);
            let mut wins = Vec::new();
            let cached_fetched_at = 0i64;
            if cred.source_kind == "swivox_codex" {
                let official = crate::official_accounts::load_official_accounts_state();
                if let Some(acc) = official.accounts.iter().find(|a| a.id == cred.raw_account_id)
                    && let Some(ref q) = acc.quota
                {
                    if q.hourly_window_present != Some(false) {
                        wins.push(providers::QuotaWindowReading {
                            id: "five-hour".to_string(),
                            short_label: "5h".to_string(),
                            display_label: "5 小时".to_string(),
                            is_five_hour: true,
                            remaining_percent: f64::from(q.hourly_percentage).clamp(0.0, 100.0),
                            reset_at: q.hourly_reset_time,
                            window_active: None,
                        });
                    }
                    if q.weekly_window_present != Some(false) {
                        wins.push(providers::QuotaWindowReading {
                            id: "seven-day".to_string(),
                            short_label: "7d".to_string(),
                            display_label: "7 天".to_string(),
                            is_five_hour: false,
                            remaining_percent: f64::from(q.weekly_percentage).clamp(0.0, 100.0),
                            reset_at: q.weekly_reset_time,
                            window_active: None,
                        });
                    }
                }
            } else if let Some(ref pid) = cred.plugin_id
                && pid != "codex"
                && cred.source_kind != "swivox_ag"
            {
                if let Some(cached_groups) =
                    crate::plugin_runner::cached_lamplighter_quotas_for_account(
                        pid,
                        &cred.raw_account_id,
                    )
                    && !cached_groups.is_empty()
                {
                    let multi = cached_groups.len() > 1 || is_google_cloudcode_provider(&cred.provider);
                    for sg in cached_groups {
                        let gwins: Vec<providers::QuotaWindowReading> = sg
                            .windows
                            .into_iter()
                            .map(|w| providers::QuotaWindowReading {
                                id: w.id,
                                short_label: w.short_label,
                                display_label: w.display_label,
                                is_five_hour: w.is_five_hour,
                                remaining_percent: w.remaining_percent,
                                reset_at: w.reset_at,
                                window_active: w.window_active,
                            })
                            .collect();
                        let sub_gkey = format!(
                            "{}:{}:{}",
                            cred.provider, cred.account_key, sg.raw_group_key
                        );
                        let sub_lbl = if multi {
                            format!("{disp_label} · {}", sg.source_label)
                        } else {
                            disp_label.clone()
                        };
                        let ignite_sup = provider_supports_ignition(&cred.provider)
                            && gwins.iter().any(|w| w.is_five_hour);
                        let ignite_allowed = ignite_sup
                            && if is_google_cloudcode_provider(&cred.provider) {
                                cfg.is_cloudcode_group_ignite_enabled(&cred.provider, &sg.source_label)
                            } else {
                                rule.ignite
                            };
                        let ts = client_state
                            .scheduler
                            .get(&sub_gkey)
                            .cloned()
                            .unwrap_or_default();
                        let reset_5h = gwins.iter().find(|w| w.is_five_hour).and_then(|w| w.reset_at);
                        let seven_exh = gwins
                            .iter()
                            .any(|w| !w.is_five_hour && w.remaining_percent <= 0.01);
                        let next_ig = if ignite_allowed && !seven_exh {
                            ignite::compute_next_ignition_due_for_client(&cfg, cid, &ts, reset_5h, now)
                        } else {
                            None
                        };
                        label_map.insert(
                            sub_gkey.clone(),
                            (cred.provider.clone(), sub_lbl.clone(), weight),
                        );
                        groups.push(MonitoredGroupView {
                            client_id: cid.clone(),
                            group_key: sub_gkey,
                            account_key: cred.account_key.clone(),
                            provider: cred.provider.clone(),
                            account_email: cred.email.clone(),
                            source_kind: cred.source_kind.clone(),
                            display_label: sub_lbl,
                            group_title: sg.source_label,
                            plan_name: plan_name.clone(),
                            weight,
                            custom_weight,
                            effective_proxy: effective_proxy.clone(),
                            windows: gwins,
                            ignite_supported: ignite_sup,
                            ignite_enabled: ignite_allowed,
                            seven_day_exhausted: seven_exh,
                            next_ignition_at: next_ig,
                            last_ignition_at: (ts.last_success_at > 0).then_some(ts.last_success_at),
                            last_ignition_model: ts.last_model,
                            paused_reason: (ts.paused_until > now)
                                .then_some(ts.paused_reason)
                                .flatten(),
                            last_updated_at: sg.fetched_at,
                        });
                    }
                    continue;
                }
            } else if cred.source_kind == "swivox_ag" {
                let cached_q = crate::antigravity::load_antigravity_state()
                    .accounts
                    .into_iter()
                    .find(|a| a.id == cred.raw_account_id)
                    .and_then(|a| a.quota);
                if let Some(ref q) = cached_q {
                    for grp in &q.groups {
                        let mut gwins = Vec::new();
                        if let Some(p5) = grp.five_hour_percentage {
                            gwins.push(providers::QuotaWindowReading {
                                id: "five-hour".to_string(),
                                short_label: "5h".to_string(),
                                display_label: "5 小时".to_string(),
                                is_five_hour: true,
                                remaining_percent: p5,
                                reset_at: grp.five_hour_reset_time,
                                window_active: grp.five_hour_window_active,
                            });
                        }
                        if let Some(p7) = grp.weekly_percentage {
                            gwins.push(providers::QuotaWindowReading {
                                id: "seven-day".to_string(),
                                short_label: "7d".to_string(),
                                display_label: "7 天".to_string(),
                                is_five_hour: false,
                                remaining_percent: p7,
                                reset_at: grp.weekly_reset_time,
                                window_active: None,
                            });
                        }
                        let sub_gkey = format!(
                            "{}:{}:{}:{}",
                            cred.provider, cred.account_key, cred.provider, grp.group_id
                        );
                        let sub_lbl = format!("{disp_label} · {}", grp.display_name);
                        let ignite_allowed = cfg
                            .is_cloudcode_group_ignite_enabled(&cred.provider, &grp.display_name);
                        let ts = client_state
                            .scheduler
                            .get(&sub_gkey)
                            .cloned()
                            .unwrap_or_default();
                        let reset_5h = gwins.iter().find(|w| w.is_five_hour).and_then(|w| w.reset_at);
                        let next_ig = if ignite_allowed {
                            ignite::compute_next_ignition_due_for_client(&cfg, cid, &ts, reset_5h, now)
                        } else {
                            None
                        };
                        label_map.insert(
                            sub_gkey.clone(),
                            (cred.provider.clone(), sub_lbl.clone(), weight),
                        );
                        groups.push(MonitoredGroupView {
                            client_id: cid.clone(),
                            group_key: sub_gkey,
                            account_key: cred.account_key.clone(),
                            provider: cred.provider.clone(),
                            account_email: cred.email.clone(),
                            source_kind: cred.source_kind.to_string(),
                            display_label: sub_lbl,
                            group_title: grp.display_name.clone(),
                            plan_name: plan_name.clone(),
                            weight,
                            custom_weight,
                            effective_proxy: effective_proxy.clone(),
                            windows: gwins,
                            ignite_supported: true,
                            ignite_enabled: ignite_allowed,
                            seven_day_exhausted: grp.weekly_exhausted,
                            next_ignition_at: next_ig,
                            last_ignition_at: (ts.last_success_at > 0).then_some(ts.last_success_at),
                            last_ignition_model: ts.last_model,
                            paused_reason: (ts.paused_until > now)
                                .then_some(ts.paused_reason)
                                .flatten(),
                            last_updated_at: q.updated_at,
                        });
                    }
                    continue;
                }
            }

            let ignite_sup = provider_supports_ignition(&cred.provider)
                && wins.iter().any(|w| w.is_five_hour);
            let ignite_en = ignite_sup && rule.ignite;
            let ts = client_state.scheduler.get(&gkey).cloned().unwrap_or_default();
            let reset_5h = wins.iter().find(|w| w.is_five_hour).and_then(|w| w.reset_at);
            let seven_exh = wins
                .iter()
                .any(|w| !w.is_five_hour && w.remaining_percent <= 0.01);
            let next_ig = if ignite_en && !seven_exh {
                ignite::compute_next_ignition_due_for_client(&cfg, cid, &ts, reset_5h, now)
            } else {
                None
            };
            label_map.insert(
                gkey.clone(),
                (cred.provider.clone(), disp_label.clone(), weight),
            );
            let last_updated_at = client_state
                .groups
                .get(&gkey)
                .map(|g| g.last_seen)
                .unwrap_or(0)
                .max(cached_fetched_at);
            groups.push(MonitoredGroupView {
                client_id: cid.clone(),
                group_key: gkey,
                account_key: cred.account_key.clone(),
                provider: cred.provider.clone(),
                account_email: cred.email.clone(),
                source_kind: cred.source_kind.to_string(),
                display_label: disp_label.clone(),
                group_title: provider_display_title(&cred.provider).to_string(),
                plan_name,
                weight,
                custom_weight,
                effective_proxy,
                windows: wins,
                ignite_supported: ignite_sup,
                ignite_enabled: ignite_en,
                seven_day_exhausted: seven_exh,
                next_ignition_at: next_ig,
                last_ignition_at: (ts.last_success_at > 0).then_some(ts.last_success_at),
                last_ignition_model: ts.last_model,
                paused_reason: (ts.paused_until > now)
                    .then_some(ts.paused_reason)
                    .flatten(),
                last_updated_at,
            });
        }
    }

    let (history_series, events) = if target_clients.is_empty() {
        (Vec::new(), Vec::new())
    } else if target_clients.len() == 1 {
        store::query_client_history_and_events(&target_clients[0], history_hours, None, &label_map)
    } else {
        store::query_history_and_events(history_hours, None, &label_map)
    };

    let poll_int = cfg.poll_interval_seconds.max(60) as i64;
    let next_poll = if min_next_poll < i64::MAX && min_next_poll > now {
        min_next_poll
    } else {
        ((now / poll_int) + 1) * poll_int
    };

    LamplighterSnapshot {
        config: cfg,
        groups,
        history_series,
        events,
        client_effective_proxies: build_client_effective_proxies(),
        last_poll_at: max_last_poll,
        next_poll_at: next_poll,
    }
}

/// 根据磁盘缓存与内存快照组装全局即时可读的 `LamplighterSnapshot`（不发起网络请求，毫秒级返回）。
pub fn get_lamplighter_snapshot() -> LamplighterSnapshot {
    get_lamplighter_snapshot_for_client(None, 12)
}

/// 按指定客户端隔离范围立即主动刷新配额与自动点火计划。
pub async fn refresh_client_now(client_filter: Option<&str>) -> anyhow::Result<LamplighterSnapshot> {
    run_poll_and_ignition_cycle_for_client(client_filter, true).await?;
    Ok(get_lamplighter_snapshot_for_client(client_filter, 12))
}

/// 立即主动刷新全部监控账号的配额、评估阈值/恢复/套餐变化提醒并刷新自动点火计划。
pub async fn refresh_all_now() -> anyhow::Result<LamplighterSnapshot> {
    refresh_client_now(None).await
}

/// 手动点击「立即点火」：对指定 `group_key` 使用其所属客户端与账号隔离代理立即发送最小点火请求，并复用确认阶段配额直接更新缓存后返回。
pub async fn manual_ignite_group(group_key: &str) -> anyhow::Result<String> {
    let cfg = store::load_config();
    let creds = providers::collect_unified_credentials(&cfg);

    let (mut target_cred, disp_label) = creds
        .into_iter()
        .find(|(c, _)| group_key.contains(&format!(":{}:", c.account_key)))
        .context("未找到该额度组对应的账号凭据")?;

    let client_id = target_cred.client_id.clone();
    let mut state = store::load_client_state(&client_id);

    let group_title = provider_display_title(&target_cred.provider);
    let group_label: &str = if group_key.ends_with(":claude_gpt") {
        "Claude / GPT"
    } else if group_key.ends_with(":argon") {
        "Gemini 4 Argon"
    } else if is_google_cloudcode_provider(&target_cred.provider) {
        "Gemini"
    } else {
        group_title.as_str()
    };
    let display_full_label = if is_google_cloudcode_provider(&target_cred.provider) {
        format!("{disp_label} · {group_label}")
    } else {
        disp_label.clone()
    };

    let prev_verified_model = state
        .scheduler
        .get(group_key)
        .and_then(|ts| ts.last_model.clone());
    let req_ts = Utc::now().timestamp();
    match ignite::execute_ignition_once(
        &cfg,
        &mut target_cred,
        group_key,
        group_label,
        prev_verified_model.as_deref(),
    )
    .await
    {
        Ok(res) => {
            let finish_now = Utc::now().timestamp();
            {
                let ts = state.scheduler.entry(group_key.to_string()).or_default();
                ts.last_success_at = finish_now;
                ts.last_model = Some(res.model_used.clone());
                ts.consecutive_failures = 0;
                ts.retry_at = 0;
                ts.paused_until = 0;
                ts.paused_reason = None;
                ts.rolling_reset = false;
                ts.last_reset_seen = res.confirmed_reset_at;
                ts.last_seen_at = finish_now;
            }

            // 原地用确认阶段已拿到的最新配额刷新当前账号缓存与历史采样，避免再串行重查同客户端所有账号
            if !res.refreshed_groups.is_empty() {
                let detected_raw_plan = res
                    .refreshed_groups
                    .iter()
                    .find_map(|g| g.detected_plan.clone())
                    .or_else(|| {
                        state
                            .plans
                            .get(&target_cred.account_key)
                            .map(|p| p.plan.clone())
                            .filter(|s| !s.is_empty())
                    })
                    .or_else(|| target_cred.cached_plan.clone());
                let (plan_name, weight, custom_weight) = providers::resolve_account_plan_and_weight(
                    &cfg,
                    &target_cred.account_key,
                    &target_cred.provider,
                    detected_raw_plan.as_deref(),
                );
                let rule = cfg.provider_rule(&target_cred.provider);
                let effective_proxy = describe_cred_effective_proxy(&target_cred);
                let mut refreshed_views = Vec::new();

                for rg in res.refreshed_groups {
                    let gkey = format!(
                        "{}:{}:{}",
                        target_cred.provider, target_cred.account_key, rg.raw_group_key
                    );
                    let rg_full_label = if is_google_cloudcode_provider(&target_cred.provider) {
                        format!("{disp_label} · {}", rg.source_label)
                    } else {
                        disp_label.clone()
                    };

                    let gs = state.groups.entry(gkey.clone()).or_default();
                    gs.label = rg_full_label.clone();
                    gs.last_seen = finish_now;
                    gs.active_windows = Some(rg.windows.iter().map(|w| w.id.clone()).collect());

                    for w in &rg.windows {
                        store::append_client_history_sample(
                            &client_id,
                            finish_now,
                            &gkey,
                            &w.id,
                            w.remaining_percent,
                            w.reset_at,
                            "active",
                        );
                        let ws = gs.windows.entry(w.id.clone()).or_default();
                        ws.remaining = w.remaining_percent;
                        ws.reset = w.reset_at.unwrap_or(0);
                        ws.read_at = finish_now;
                        ws.notified_severity = severity_for_remaining(&cfg, w.remaining_percent);
                        ws.exhausted = ws.notified_severity >= 4;
                    }

                    let w5 = rg.windows.iter().find(|w| w.is_five_hour);
                    let seven_exhausted = rg
                        .windows
                        .iter()
                        .any(|w| !w.is_five_hour && w.remaining_percent <= 0.01);
                    let ignite_supported =
                        provider_supports_ignition(&target_cred.provider) && w5.is_some();
                    let ignite_enabled = ignite_supported
                        && if is_google_cloudcode_provider(&target_cred.provider) {
                            cfg.is_cloudcode_group_ignite_enabled(
                                &target_cred.provider,
                                &rg.source_label,
                            )
                        } else {
                            rule.ignite
                        };

                    let ts_entry = state.scheduler.entry(gkey.clone()).or_default();
                    if let Some(win5) = w5 {
                        ignite::observe_five_hour_reset(
                            ts_entry,
                            win5.reset_at,
                            finish_now,
                            false,
                            win5.window_active,
                        );
                    }
                    let next_due = if ignite_enabled && !seven_exhausted {
                        ignite::compute_next_ignition_due_for_client(
                            &cfg,
                            &client_id,
                            ts_entry,
                            w5.and_then(|w| w.reset_at),
                            finish_now,
                        )
                    } else {
                        None
                    };

                    refreshed_views.push(MonitoredGroupView {
                        client_id: client_id.clone(),
                        group_key: gkey,
                        account_key: target_cred.account_key.clone(),
                        provider: target_cred.provider.clone(),
                        account_email: target_cred.email.clone(),
                        source_kind: target_cred.source_kind.to_string(),
                        display_label: rg_full_label,
                        group_title: rg.source_label,
                        plan_name: plan_name.clone(),
                        weight,
                        custom_weight,
                        effective_proxy: effective_proxy.clone(),
                        windows: rg.windows,
                        ignite_supported,
                        ignite_enabled,
                        seven_day_exhausted: seven_exhausted,
                        next_ignition_at: next_due,
                        last_ignition_at: (ts_entry.last_success_at > 0)
                            .then_some(ts_entry.last_success_at),
                        last_ignition_model: ts_entry.last_model.clone(),
                        paused_reason: (ts_entry.paused_until > finish_now)
                            .then(|| ts_entry.paused_reason.clone())
                            .flatten(),
                        last_updated_at: finish_now,
                    });
                }

                if let Ok(mut cache) = runtime_cache().lock()
                    && let Some(prev) = cache.groups_by_client.get(&client_id)
                    && !prev.is_empty()
                {
                    let mut updated: Vec<MonitoredGroupView> = prev
                        .iter()
                        .filter(|v| v.account_key != target_cred.account_key)
                        .cloned()
                        .collect();
                    updated.extend(refreshed_views);
                    cache.groups_by_client.insert(client_id.clone(), updated);
                    cache.last_poll_by_client.insert(client_id.clone(), finish_now);
                }
            }

            let _ = store::save_client_state(&client_id, &state);

            let clock = notify::format_local_mmdd_hhmm(res.confirmed_reset_at);
            store::append_client_event_record(
                &client_id,
                &LamplighterEventRecord {
                    timestamp: finish_now,
                    group_key: group_key.to_string(),
                    kind: "ignite".to_string(),
                    level: "info".to_string(),
                    label: display_full_label.clone(),
                    message: format!(
                        "{display_full_label} 手动点火成功（{}），下次重置 {clock}",
                        res.model_used
                    ),
                    detail: Some(format!("model={} · reset={clock}", res.model_used)),
                },
            );

            Ok(format!(
                "{display_full_label} 点火成功（模型：{}），新 5 小时窗口将于 {clock} 重置。",
                res.model_used
            ))
        }
        Err(err) => {
            store::append_client_event_record(
                &client_id,
                &LamplighterEventRecord {
                    timestamp: req_ts,
                    group_key: group_key.to_string(),
                    kind: "ignite_failed".to_string(),
                    level: "error".to_string(),
                    label: display_full_label.clone(),
                    message: format!("{display_full_label} 手动点火失败：{err}"),
                    detail: None,
                },
            );
            Err(err)
        }
    }
}

/// 发送一条测试通知以验证 Bark 或通用 Webhook 配置是否可用。
pub async fn send_test_notification(cfg_override: Option<LamplighterConfig>) -> anyhow::Result<String> {
    let mut cfg = cfg_override.unwrap_or_else(store::load_config);
    cfg.normalize();
    if !cfg.notifications_configured() {
        bail!("请先填写 Bark 推送地址或通用 Webhook 地址。");
    }
    let msg = notify::OutboundNotification {
        kind: "test".to_string(),
        priority: "normal",
        title: "🕯️ Swivox Lamplighter 测试通知".to_string(),
        body: "点灯人额度监控与自动点火推送通道正常。".to_string(),
        jump_url: None,
    };
    notify::send_notification(&cfg, &msg).await?;
    Ok("测试推送已成功送达。".to_string())
}

/// 供 `protocol_proxy.rs` 按实际发起请求的账号凭据异步记录被动响应头额度（严格按客户端与账号精确匹配，绝不跨账号串扰）。
pub fn observe_passive_headers_for_account(
    headers: &BTreeMap<String, String>,
    chatgpt_account_id: Option<&str>,
    access_token: Option<&str>,
    requested_at: i64,
) {
    let Some((provider, windows)) =
        providers::parse_passive_response_headers(headers, requested_at)
    else {
        return;
    };
    let cfg = store::load_config();
    if !cfg.enabled {
        return;
    }
    let creds = providers::collect_unified_credentials(&cfg);
    let target_cred = if provider == "codex" {
        let aid = chatgpt_account_id.map(str::trim).filter(|s| !s.is_empty());
        let at = access_token.map(str::trim).filter(|s| !s.is_empty());
        if let Some(target_aid) = aid {
            creds
                .iter()
                .find(|(c, _)| {
                    c.client_id == "codex"
                        && c.chatgpt_account_id.as_deref().map(str::trim) == Some(target_aid)
                        && (at.is_none() || Some(c.access_token.trim()) == at)
                })
                .or_else(|| {
                    creds.iter().find(|(c, _)| {
                        c.client_id == "codex"
                            && c.chatgpt_account_id.as_deref().map(str::trim) == Some(target_aid)
                    })
                })
                .map(|(c, _)| c.clone())
        } else if let Some(target_at) = at {
            creds
                .into_iter()
                .find(|(c, _)| c.client_id == "codex" && c.access_token.trim() == target_at)
                .map(|(c, _)| c)
        } else {
            let active_id = crate::official_accounts::load_official_accounts_state().active_account_id;
            active_id.and_then(|act| {
                creds
                    .into_iter()
                    .find(|(c, _)| c.source_kind == "swivox_codex" && c.raw_account_id == act)
                    .map(|(c, _)| c)
            })
        }
    } else {
        let at = access_token.map(str::trim).filter(|s| !s.is_empty());
        if let Some(target_at) = at {
            creds
                .into_iter()
                .find(|(c, _)| c.provider == provider && c.access_token.trim() == target_at)
                .map(|(c, _)| c)
        } else {
            let matches: Vec<_> = creds
                .into_iter()
                .filter(|(c, _)| c.provider == provider)
                .collect();
            (matches.len() == 1).then(|| matches.into_iter().next().map(|(c, _)| c)).flatten()
        }
    };

    let Some(cred) = target_cred else {
        return;
    };

    let gkey = format!("{provider}:{}:{provider}:main", cred.account_key);
    let now = Utc::now().timestamp();
    for w in &windows {
        store::append_client_history_sample(
            &cred.client_id,
            now,
            &gkey,
            &w.id,
            w.remaining_percent,
            w.reset_at,
            "passive",
        );
    }
    if let Ok(mut cache) = runtime_cache().lock() {
        cache.last_passive_at.insert(cred.account_key, now);
    }
}

async fn run_poll_and_ignition_cycle_for_client(
    client_filter: Option<&str>,
    force_active: bool,
) -> anyhow::Result<()> {
    let cfg = store::load_config();
    if !cfg.enabled && !force_active {
        return Ok(());
    }

    crate::plugin_runner::sync_enabled_plugins_lamplighter_accounts().await;
    let active_clients = active_isolated_client_ids();
    let target_clients: Vec<String> = match client_filter.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let norm = normalize_client_id(raw);
            if active_clients.contains(&norm) {
                vec![norm]
            } else {
                Vec::new()
            }
        }
        None => active_clients,
    };

    let all_creds = providers::collect_unified_credentials(&cfg);
    let now = Utc::now().timestamp();
    let poll_int = cfg.poll_interval_seconds.max(60) as i64;
    let next_poll = ((now / poll_int) + 1) * poll_int;
    let mut pending_notifications: Vec<notify::OutboundNotification> = Vec::new();

    for cid in &target_clients {
        let mut state = store::load_client_state(cid);
        let client_creds: Vec<_> = all_creds
            .iter()
            .filter(|(c, _)| &c.client_id == cid)
            .cloned()
            .collect();
        let valid_account_keys: std::collections::HashSet<String> = client_creds
            .iter()
            .map(|(c, _)| c.account_key.clone())
            .collect();
        let mut refreshed_account_keys: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut seen_groups_by_account: BTreeMap<String, std::collections::HashSet<String>> =
            BTreeMap::new();
        let mut updated_views: Vec<MonitoredGroupView> = Vec::new();

        let mut active_creds = Vec::new();
        for (cred, base_label) in client_creds {
            // 凭据认证失败降频：连续 HTTP 401 达 6 次以上且凭据指纹未变化时，从每 5 分钟降频为每 60 分钟探测一次；
            // 一旦检测到用户重新登录/刷新（指纹变化）或手动刷新（force_active），立即恢复探测。
            let fp = cred.credential_fingerprint();
            if let Some(ct) = state.credentials.get_mut(&cred.account_key) {
                if !ct.fingerprint.is_empty() && ct.fingerprint != fp {
                    *ct = store::CredentialTrackState::default();
                } else if !force_active
                    && ct.problem_kind == "auth"
                    && ct.consecutive_query_failures >= 6
                    && ct.last_probe_at > 0
                    && now - ct.last_probe_at < 3_600
                {
                    continue;
                }
            }
            if !force_active
                && cred.provider == "codex"
                && cfg.passive_skip_seconds > 0
            {
                let skip = runtime_cache().lock().ok().is_some_and(|c| {
                    let lp = c.last_passive_at.get(&cred.account_key).copied().unwrap_or(0);
                    let la = c.last_active_at.get(&cred.account_key).copied().unwrap_or(0);
                    now - lp <= cfg.passive_skip_seconds as i64
                        && now - la < (cfg.passive_skip_max_minutes as i64 * 60)
                });
                if skip {
                    continue;
                }
            }
            active_creds.push((cred, base_label));
        }

        let timeout_secs = cfg.request_timeout_seconds;
        let query_results = futures_util::future::join_all(
            active_creds.into_iter().map(|(mut cred, base_label)| async move {
                let res = providers::query_credential_quotas(&mut cred, timeout_secs).await;
                (cred, base_label, res)
            }),
        )
        .await;

        for (mut cred, base_label, query_res) in query_results {
            let rule = cfg.provider_rule(&cred.provider);
            let effective_proxy = describe_cred_effective_proxy(&cred);

            match query_res {
                Ok(raw_groups) => {
                    refreshed_account_keys.insert(cred.account_key.clone());
                    if let Ok(mut cache) = runtime_cache().lock() {
                        cache.last_active_at.insert(cred.account_key.clone(), now);
                    }

                    if let Some(ct) = state.credentials.get_mut(&cred.account_key) {
                        ct.consecutive_query_failures = 0;
                        if !ct.problem_kind.is_empty() && !ct.from_ignition {
                            if ct.notified {
                                pending_notifications.push(notify::OutboundNotification {
                                    kind: "credential_ok".to_string(),
                                    priority: "normal",
                                    title: format!("✅ {base_label} 凭证已恢复"),
                                    body: "额度查询已恢复正常。".to_string(),
                                    jump_url: None,
                                });
                            }
                            *ct = store::CredentialTrackState::default();
                        }
                    }

                    let detected_raw_plan = raw_groups
                        .iter()
                        .find_map(|g| g.detected_plan.clone())
                        .or_else(|| cred.cached_plan.clone());
                    let (plan_name, weight, custom_weight) =
                        providers::resolve_account_plan_and_weight(
                            &cfg,
                            &cred.account_key,
                            &cred.provider,
                            detected_raw_plan.as_deref(),
                        );
                    let mut plan_rebased = false;
                    if !plan_name.is_empty() {
                        let pt = state.plans.entry(cred.account_key.clone()).or_default();
                        if !pt.plan.is_empty() && pt.plan != plan_name {
                            let old_plan = pt.plan.clone();
                            plan_rebased = true;
                            store::append_client_event_record(
                                cid,
                                &LamplighterEventRecord {
                                    timestamp: now,
                                    group_key: cred.account_key.clone(),
                                    kind: "plan_change".to_string(),
                                    level: "info".to_string(),
                                    label: base_label.clone(),
                                    message: format!("{base_label} 套餐变更：{old_plan} → {plan_name}"),
                                    detail: None,
                                },
                            );
                            pending_notifications.push(notify::OutboundNotification {
                                kind: "plan".to_string(),
                                priority: "high",
                                title: format!("🎫 {base_label} · 套餐 {old_plan} → {plan_name}"),
                                body: "该账号的额度提醒基线已按新套餐重新开始。".to_string(),
                                jump_url: None,
                            });
                        }
                        pt.plan = plan_name.clone();
                        pt.checked_at = now;
                    }

                    let seen_for_acc = seen_groups_by_account
                        .entry(cred.account_key.clone())
                        .or_default();
                    for rg in raw_groups {
                        let gkey = format!("{}:{}:{}", cred.provider, cred.account_key, rg.raw_group_key);
                        seen_for_acc.insert(gkey.clone());
                        let full_label = if is_google_cloudcode_provider(&cred.provider) {
                            format!("{base_label} · {}", rg.source_label)
                        } else {
                            base_label.clone()
                        };

                        let gs = state.groups.entry(gkey.clone()).or_default();
                        gs.label = full_label.clone();
                        gs.last_seen = now;
                        gs.active_windows = Some(rg.windows.iter().map(|w| w.id.clone()).collect());

                        let all_lines: Vec<String> = rg
                            .windows
                            .iter()
                            .map(|w| {
                                notify::format_window_summary_line(
                                    &w.short_label,
                                    w.remaining_percent,
                                    w.reset_at,
                                    now,
                                    false,
                                )
                            })
                            .collect();

                        for w in &rg.windows {
                            store::append_client_history_sample(
                                cid,
                                now,
                                &gkey,
                                &w.id,
                                w.remaining_percent,
                                w.reset_at,
                                "active",
                            );
                            let sev = severity_for_remaining(&cfg, w.remaining_percent);
                            let is_first = !gs.windows.contains_key(&w.id);
                            let ws = gs.windows.entry(w.id.clone()).or_default();

                            if is_first || ws.rebase || plan_rebased {
                                ws.remaining = w.remaining_percent;
                                ws.reset = w.reset_at.unwrap_or(0);
                                ws.read_at = now;
                                ws.notified_severity = sev;
                                ws.exhausted = sev >= 4;
                                ws.rebase = false;
                                continue;
                            }

                            if let Some(rst) = w.reset_at
                                && ws.ended_reset > 0
                                && (rst - ws.ended_reset).abs() <= 10
                                && rst > now
                            {
                                ws.bounce_readings += 1;
                                if ws.bounce_since == 0 {
                                    ws.bounce_since = now;
                                }
                                if ws.bounce_readings >= 3 && now - ws.bounce_since >= 1800 {
                                    ws.ended_reset = 0;
                                    ws.notified_severity = sev;
                                }
                                continue;
                            }
                            ws.bounce_readings = 0;
                            ws.bounce_since = 0;

                            let prev_rst = ws.reset;
                            let new_rst = w.reset_at.unwrap_or(0);
                            let cycle_reset = (prev_rst > 0 && new_rst > prev_rst + 60)
                                || (ws.remaining + 20.0 < w.remaining_percent
                                    && w.remaining_percent >= 95.0);

                            if cycle_reset {
                                let prev_rem = ws.remaining;
                                let was_exhausted = ws.exhausted;
                                ws.ended_reset = prev_rst;
                                ws.notified_severity = sev;
                                ws.exhausted = sev >= 4;

                                let rec_mode = if w.is_five_hour {
                                    cfg.recovery_notify.five_hour.as_str()
                                } else {
                                    cfg.recovery_notify.seven_day.as_str()
                                };
                                let should_notify = match rec_mode {
                                    "all" => prev_rem < 99.5,
                                    "after_exhausted" => was_exhausted,
                                    _ => false,
                                };
                                if should_notify {
                                    let mut body_lines = vec![format!(
                                        "上周期剩余：{} {:.0}%",
                                        w.short_label, prev_rem
                                    )];
                                    body_lines.extend(all_lines.clone());
                                    pending_notifications.push(notify::OutboundNotification {
                                        kind: "recovery".to_string(),
                                        priority: "normal",
                                        title: format!("✅ {full_label} · {} 已恢复", w.short_label),
                                        body: body_lines.join("\n"),
                                        jump_url: None,
                                    });
                                }
                            } else if sev > ws.notified_severity {
                                ws.notified_severity = sev;
                                if sev >= 4 {
                                    ws.exhausted = true;
                                }
                                let emoji = if sev == 1 { "🟡" } else { "🔴" };
                                let prio = if sev >= 3 { "high" } else { "normal" };
                                let dur = w
                                    .reset_at
                                    .map(|r| {
                                        format!(" | {}", notify::compact_duration_label(r - now, false))
                                    })
                                    .unwrap_or_default();
                                pending_notifications.push(notify::OutboundNotification {
                                    kind: "quota".to_string(),
                                    priority: prio,
                                    title: format!(
                                        "{emoji} {full_label} · {} {:.0}%{dur}",
                                        w.short_label, w.remaining_percent
                                    ),
                                    body: all_lines.join("\n"),
                                    jump_url: None,
                                });
                            }

                            if let Some(rst) = w.reset_at.filter(|r| *r > now) {
                                let lead = if w.is_five_hour { 3600 } else { 86_400 };
                                let rem_mode = if w.is_five_hour {
                                    cfg.reset_reminder.five_hour.as_str()
                                } else {
                                    cfg.reset_reminder.seven_day.as_str()
                                };
                                let remind_ok = match rem_mode {
                                    "all" => true,
                                    "has_remaining" => w.remaining_percent > cfg.critical_threshold,
                                    _ => false,
                                };
                                if remind_ok
                                    && rst - now <= lead
                                    && (ws.reset_notice_sent_for - rst).abs() > 60
                                {
                                    ws.reset_notice_sent_for = rst;
                                    pending_notifications.push(notify::OutboundNotification {
                                        kind: "reminder".to_string(),
                                        priority: "normal",
                                        title: format!("⏰ {full_label} · {} 重置提醒", w.short_label),
                                        body: all_lines.join("\n"),
                                        jump_url: None,
                                    });
                                }
                            }

                            ws.remaining = w.remaining_percent;
                            ws.reset = new_rst;
                            ws.read_at = now;
                        }

                        let initial_reset_5h =
                            rg.windows.iter().find(|w| w.is_five_hour).and_then(|w| w.reset_at);
                        let initial_active_5h = rg
                            .windows
                            .iter()
                            .find(|w| w.is_five_hour)
                            .and_then(|w| w.window_active);
                        let has_five_hour = rg.windows.iter().any(|w| w.is_five_hour);
                        let seven_exhausted = rg
                            .windows
                            .iter()
                            .any(|w| !w.is_five_hour && w.remaining_percent <= 0.01);
                        let ignite_supported =
                            provider_supports_ignition(&cred.provider) && has_five_hour;
                        let ignite_enabled = ignite_supported
                            && if is_google_cloudcode_provider(&cred.provider) {
                                cfg.is_cloudcode_group_ignite_enabled(
                                    &cred.provider,
                                    &rg.source_label,
                                )
                            } else {
                                rule.ignite
                            };

                        let ts = state.scheduler.entry(gkey.clone()).or_default();
                        // 熔断到期自动清理；且若此前因过期 access_token (HTTP 401) 被误熔断，而本轮配额查询已携新 Token 成功，立即自愈恢复
                        if (ts.paused_until > 0 && ts.paused_until <= now)
                            || ts
                                .paused_reason
                                .as_deref()
                                .is_some_and(|r| r.to_ascii_lowercase().contains("http 401"))
                        {
                            ts.paused_until = 0;
                            ts.paused_reason = None;
                            ts.consecutive_failures = 0;
                            ts.retry_at = 0;
                        }
                        let was_rolling = ts.rolling_reset;
                        if has_five_hour {
                            ignite::observe_five_hour_reset(
                                ts,
                                initial_reset_5h,
                                now,
                                false,
                                initial_active_5h,
                            );
                        }
                        if !was_rolling
                            && ts.rolling_reset
                            && ts.last_success_at > 0
                            && now - ts.last_success_at < 1800
                            && let Some(ref prev_model) = ts.last_model
                        {
                            // 防御性兜底：若上一轮点火记录的模型在下一轮采样仍表现为 5h 浮动占位（未真正开启窗口），自动拉黑 24h 并换用下一候选模型
                            ignite::mark_model_refused_24h(cid, &gkey, prev_model, now);
                        }

                        let mut next_due = if ignite_enabled && !seven_exhausted {
                            ignite::compute_next_ignition_due_for_client(
                                &cfg,
                                cid,
                                ts,
                                initial_reset_5h,
                                now,
                            )
                        } else {
                            None
                        };

                        let mut current_windows = rg.windows;
                        if let Some(due) = next_due
                            && due <= now
                            && cfg.ignition_for_client(cid).enabled
                        {
                            let prev_verified_model = (!ts.rolling_reset)
                                .then(|| ts.last_model.clone())
                                .flatten();
                            match ignite::execute_ignition_once(
                                &cfg,
                                &mut cred,
                                &gkey,
                                &rg.source_label,
                                prev_verified_model.as_deref(),
                            )
                            .await
                            {
                                Ok(res) => {
                                    ts.last_success_at = now;
                                    ts.last_model = Some(res.model_used.clone());
                                    ts.consecutive_failures = 0;
                                    ts.retry_at = 0;
                                    ts.paused_until = 0;
                                    ts.paused_reason = None;
                                    ts.rolling_reset = false;
                                    ts.last_reset_seen = res.confirmed_reset_at;
                                    ts.last_seen_at = now;
                                    if let Some(refreshed_grp) = res
                                        .refreshed_groups
                                        .into_iter()
                                        .find(|g| g.raw_group_key == rg.raw_group_key)
                                    {
                                        let gs = state.groups.entry(gkey.clone()).or_default();
                                        gs.last_seen = now;
                                        gs.active_windows = Some(
                                            refreshed_grp
                                                .windows
                                                .iter()
                                                .map(|w| w.id.clone())
                                                .collect(),
                                        );
                                        for w in &refreshed_grp.windows {
                                            let ws = gs.windows.entry(w.id.clone()).or_default();
                                            ws.remaining = w.remaining_percent;
                                            ws.reset = w.reset_at.unwrap_or(0);
                                            ws.read_at = now;
                                            ws.notified_severity =
                                                severity_for_remaining(&cfg, w.remaining_percent);
                                            ws.exhausted = ws.notified_severity >= 4;
                                        }
                                        current_windows = refreshed_grp.windows;
                                    }
                                    next_due = ignite::compute_next_ignition_due_for_client(
                                        &cfg,
                                        cid,
                                        ts,
                                        Some(res.confirmed_reset_at),
                                        now,
                                    );
                                    let clock = notify::format_local_mmdd_hhmm(res.confirmed_reset_at);
                                    store::append_client_event_record(
                                        cid,
                                        &LamplighterEventRecord {
                                            timestamp: now,
                                            group_key: gkey.clone(),
                                            kind: "ignite".to_string(),
                                            level: "info".to_string(),
                                            label: full_label.clone(),
                                            message: format!(
                                                "{full_label} 自动点火成功（{}），下次重置 {clock}",
                                                res.model_used
                                            ),
                                            detail: None,
                                        },
                                    );
                                }
                                Err(err) => {
                                    let err_s = err.to_string();
                                    store::append_client_event_record(
                                        cid,
                                        &LamplighterEventRecord {
                                            timestamp: now,
                                            group_key: gkey.clone(),
                                            kind: "ignite_failed".to_string(),
                                            level: "warn".to_string(),
                                            label: full_label.clone(),
                                            message: format!("{full_label} 自动点火失败：{err_s}"),
                                            detail: None,
                                        },
                                    );
                                    if let Some((summary, pause_to)) =
                                        ignite::record_auto_ignition_failure_for_client(
                                            &cfg, cid, ts, &err_s, now,
                                        )
                                    {
                                        let clock = notify::format_local_mmdd_hhmm(pause_to);
                                        pending_notifications.push(notify::OutboundNotification {
                                            kind: "circuit".to_string(),
                                            priority: "high",
                                            title: format!("⚠️ {full_label} 自动点火已暂停"),
                                            body: format!(
                                                "连续或高风险错误触发保护，暂停自动重试至 {clock}。\n{summary}"
                                            ),
                                            jump_url: None,
                                        });
                                    }
                                    next_due = ignite::compute_next_ignition_due_for_client(
                                        &cfg,
                                        cid,
                                        ts,
                                        initial_reset_5h,
                                        now,
                                    );
                                }
                            }
                        }

                        updated_views.push(MonitoredGroupView {
                            client_id: cid.to_string(),
                            group_key: gkey,
                            account_key: cred.account_key.clone(),
                            provider: cred.provider.clone(),
                            account_email: cred.email.clone(),
                            source_kind: cred.source_kind.to_string(),
                            display_label: full_label,
                            group_title: rg.source_label,
                            plan_name: plan_name.clone(),
                            weight,
                            custom_weight,
                            effective_proxy: effective_proxy.clone(),
                            windows: current_windows,
                            ignite_supported,
                            ignite_enabled,
                            seven_day_exhausted: seven_exhausted,
                            next_ignition_at: next_due,
                            last_ignition_at: (ts.last_success_at > 0).then_some(ts.last_success_at),
                            last_ignition_model: ts.last_model.clone(),
                            paused_reason: (ts.paused_until > now)
                                .then(|| ts.paused_reason.clone())
                                .flatten(),
                            last_updated_at: now,
                        });
                    }
                }
                Err(err) => {
                    let msg = err.to_string();
                    let lower = msg.to_ascii_lowercase();
                    if lower.contains("401")
                        || lower.contains("invalid_grant")
                        || lower.contains("unauthorized")
                    {
                        let ct = state.credentials.entry(cred.account_key.clone()).or_default();
                        ct.consecutive_query_failures += 1;
                        ct.last_probe_at = now;
                        ct.fingerprint = cred.credential_fingerprint();
                        if ct.first_failure_at == 0 {
                            ct.first_failure_at = now;
                        }
                        if ct.consecutive_query_failures >= 6 && ct.problem_kind.is_empty() {
                            ct.problem_kind = "auth".to_string();
                            ct.summary = msg.chars().take(160).collect();
                        }
                        if ct.consecutive_query_failures >= 3
                            && now - ct.first_failure_at >= 1800
                            && !ct.notified
                        {
                            ct.problem_kind = "auth".to_string();
                            ct.summary = msg.chars().take(160).collect();
                            ct.notified = true;
                            pending_notifications.push(notify::OutboundNotification {
                                kind: "credential".to_string(),
                                priority: "high",
                                title: format!("🔑 {base_label} 凭证失效"),
                                body: format!(
                                    "{}\n来源：额度查询\n重新登录或刷新凭证后将自动恢复。",
                                    ct.summary
                                ),
                                jump_url: None,
                            });
                        }
                    }
                }
            }
        }

        prune_stale_client_state(
            &mut state,
            cid,
            cfg.provider_rule(cid).monitor,
            &valid_account_keys,
            &seen_groups_by_account,
            now,
        );

        if cid == "codex" {
            let reset_msgs = notify::poll_did_codex_reset(&cfg, &mut state.codex_reset).await;
            pending_notifications.extend(reset_msgs);
        }

        let _ = store::save_client_state(cid, &state);
        if let Ok(mut cache) = runtime_cache().lock() {
            // 保留本次被动跳过或查询失败但仍存在的账号缓存项，避免单账号刷新覆盖掉同客户端其它账号。
            let mut merged: Vec<MonitoredGroupView> = cache
                .groups_by_client
                .get(cid)
                .map(|prev| {
                    prev.iter()
                        .filter(|view| {
                            valid_account_keys.contains(&view.account_key)
                                && !refreshed_account_keys.contains(&view.account_key)
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            merged.extend(updated_views);
            if !merged.is_empty() || valid_account_keys.is_empty() {
                cache.groups_by_client.insert(cid.to_string(), merged);
            }
            cache.last_poll_by_client.insert(cid.to_string(), now);
            cache.next_poll_by_client.insert(cid.to_string(), next_poll);
        }
    }

    if cfg.notifications_configured() {
        for note in &pending_notifications {
            let _ = notify::send_notification(&cfg, note).await;
        }
    }

    Ok(())
}

const STALE_GROUP_PRUNE_SECS: i64 = 3 * 86_400;

/// 清理已移除账号的持久化残留，以及活跃账号连续 3 天未被上游返回的僵尸分组（如上游禁用 `claude_gpt` 后残留的历史项）。
fn prune_stale_client_state(
    state: &mut store::LamplighterState,
    cid: &str,
    monitor_enabled: bool,
    valid_account_keys: &std::collections::HashSet<String>,
    seen_groups_by_account: &BTreeMap<String, std::collections::HashSet<String>>,
    now: i64,
) {
    let mut stale_group_keys: Vec<String> = Vec::new();
    for (gkey, gs) in &state.groups {
        let matched_valid_acc = valid_account_keys
            .iter()
            .find(|acc_key| gkey.starts_with(&format!("{cid}:{acc_key}:")));
        let should_prune = match matched_valid_acc {
            None => monitor_enabled,
            Some(acc_key) => seen_groups_by_account.get(acc_key).is_some_and(|seen| {
                !seen.contains(gkey)
                    && gs.last_seen > 0
                    && now - gs.last_seen > STALE_GROUP_PRUNE_SECS
            }),
        };
        if should_prune {
            stale_group_keys.push(gkey.clone());
        }
    }
    for gkey in &stale_group_keys {
        state.groups.remove(gkey);
        state.scheduler.remove(gkey);
    }
    if monitor_enabled {
        state.scheduler.retain(|gkey, _| {
            valid_account_keys
                .iter()
                .any(|acc_key| gkey.starts_with(&format!("{cid}:{acc_key}:")))
                && !stale_group_keys.contains(gkey)
        });
        state
            .plans
            .retain(|acc_key, _| valid_account_keys.contains(acc_key));
        state
            .credentials
            .retain(|acc_key, _| valid_account_keys.contains(acc_key));
    }
}

/// 规划下一次后台调度唤醒延迟（秒）与目标客户端（`None` = 全量客户端整点轮询，`Some(cid)` = 单客户端定向唤醒）。
/// 移除无效的 `reset - 30s` 提前探针，仅在无点火排期覆盖 `[rst, rst + 60]` 时保留单次 `rst + 5s` 过期后探针，
/// 并在 8 秒窗口内聚合密集唤醒（最小唤醒间隔 10 秒），避免短时间高频并发冲击上游。
fn plan_next_scheduler_wake(
    groups_by_client: &BTreeMap<String, Vec<MonitoredGroupView>>,
    now: i64,
    poll_interval_seconds: u64,
) -> (u64, Option<String>) {
    let poll_int = poll_interval_seconds.max(60) as i64;
    let regular_poll = ((now / poll_int) + 1) * poll_int;

    let mut special_events: Vec<(i64, String)> = Vec::new();
    for (cid, groups) in groups_by_client {
        if groups.is_empty() {
            continue;
        }
        let norm_cid = normalize_client_id(cid);
        for g in groups {
            if let Some(ig) = g.next_ignition_at
                && ig > now
                && ig < regular_poll
            {
                special_events.push((ig, norm_cid.clone()));
            }
            for w in &g.windows {
                if let Some(rst) = w.reset_at {
                    let covered_by_ignition = g
                        .next_ignition_at
                        .is_some_and(|ig| ig >= rst && ig <= rst + 60);
                    let probe = rst + 5;
                    if !covered_by_ignition && probe > now && probe < regular_poll {
                        special_events.push((probe, norm_cid.clone()));
                    }
                }
            }
        }
    }

    if special_events.is_empty() {
        return ((regular_poll - now).clamp(10, 300) as u64, None);
    }

    special_events.sort_by_key(|(t, _)| *t);
    let earliest = special_events[0].0;
    if regular_poll - earliest <= 15 {
        return ((regular_poll - now).clamp(10, 300) as u64, None);
    }

    let coalesce_horizon = (earliest + 8).min(regular_poll);
    let mut wake_at = earliest;
    let mut due_clients: Vec<String> = Vec::new();
    for (ts, cid) in &special_events {
        if *ts <= coalesce_horizon {
            if *ts > wake_at {
                wake_at = *ts;
            }
            if !due_clients.contains(cid) {
                due_clients.push(cid.clone());
            }
        }
    }

    let target_client = (due_clients.len() == 1).then(|| due_clients[0].clone());
    ((wake_at - now).clamp(10, 300) as u64, target_client)
}

async fn run_poll_and_ignition_cycle(force_active: bool) -> anyhow::Result<()> {
    run_poll_and_ignition_cycle_for_client(None, force_active).await
}

/// 启动全局单例 Lamplighter 后台调度守护（整点对齐轮询 + 聚合单次过期后探针 + 单客户端定向点火唤醒 + MCP 服务同步）。
pub fn ensure_lamplighter_engine_started(handle: tokio::runtime::Handle) {
    let slot = ENGINE_STARTED.get_or_init(|| Mutex::new(false));
    if let Ok(mut guard) = slot.lock() {
        if *guard {
            return;
        }
        *guard = true;
    }

    let handle_for_mcp = handle.clone();
    let cfg = store::load_config();
    mcp::sync_mcp_server(&handle_for_mcp, cfg.mcp_enabled, &cfg.mcp_listen, &cfg.mcp_key);

    handle.spawn(async move {
        // 启动后延迟 8 秒执行首次静默同步，不抢占 UI 冷启动资源
        tokio::time::sleep(Duration::from_secs(8)).await;
        let _ = run_poll_and_ignition_cycle(false).await;

        loop {
            let cfg = store::load_config();
            mcp::sync_mcp_server(&handle_for_mcp, cfg.mcp_enabled, &cfg.mcp_listen, &cfg.mcp_key);

            let now = Utc::now().timestamp();
            let (sleep_secs, target_client) = runtime_cache()
                .lock()
                .ok()
                .map(|cache| {
                    plan_next_scheduler_wake(
                        &cache.groups_by_client,
                        now,
                        cfg.poll_interval_seconds,
                    )
                })
                .unwrap_or((cfg.poll_interval_seconds.clamp(10, 300), None));

            tokio::time::sleep(Duration::from_secs(sleep_secs)).await;
            if store::load_config().enabled {
                let _ = run_poll_and_ignition_cycle_for_client(target_client.as_deref(), false).await;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_group(
        client_id: &str,
        group_key: &str,
        reset_at: Option<i64>,
        next_ignition_at: Option<i64>,
    ) -> MonitoredGroupView {
        MonitoredGroupView {
            client_id: client_id.to_string(),
            group_key: group_key.to_string(),
            account_key: format!("acc:{group_key}"),
            provider: client_id.to_string(),
            account_email: "test@example.com".to_string(),
            source_kind: "swivox_ag".to_string(),
            display_label: group_key.to_string(),
            group_title: "Gemini".to_string(),
            plan_name: "PRO".to_string(),
            weight: 1.0,
            custom_weight: false,
            effective_proxy: "direct".to_string(),
            windows: vec![providers::QuotaWindowReading {
                id: "five-hour".to_string(),
                short_label: "5h".to_string(),
                display_label: "5 小时".to_string(),
                is_five_hour: true,
                remaining_percent: 100.0,
                reset_at,
                window_active: Some(true),
            }],
            ignite_supported: true,
            ignite_enabled: next_ignition_at.is_some(),
            seven_day_exhausted: false,
            next_ignition_at,
            last_ignition_at: None,
            last_ignition_model: None,
            paused_reason: None,
            last_updated_at: 0,
        }
    }

    #[test]
    fn coalesces_clustered_ignitions_and_isolates_target_client() {
        let now = 1_800_000_000; // 整点对齐 300s -> next regular poll = now + 300
        let mut map: BTreeMap<String, Vec<MonitoredGroupView>> = BTreeMap::new();
        // 两个 Antigravity 组在 120s 与 125s 到期（5s 间隔），均带有 next_ignition_at = rst + 3
        map.insert(
            "antigravity".to_string(),
            vec![
                sample_group("antigravity", "g1", Some(now + 117), Some(now + 120)),
                sample_group("antigravity", "g2", Some(now + 122), Some(now + 125)),
            ],
        );
        // Codex 组在远端（500s 后）才过期
        map.insert(
            "codex".to_string(),
            vec![sample_group("codex", "c1", Some(now + 500), Some(now + 503))],
        );

        let (sleep_secs, target) = plan_next_scheduler_wake(&map, now, 300);
        // 不再在 rst - 30 (now + 87) 唤醒，而是将 now + 120 与 now + 125 聚合到 125s，且仅唤醒 antigravity
        assert_eq!(sleep_secs, 125);
        assert_eq!(target.as_deref(), Some("antigravity"));
    }

    #[test]
    fn prunes_stale_zombie_groups_while_preserving_active_ones() {
        let now = 1_800_500_000;
        let mut state = store::LamplighterState::default();
        let active_key = "antigravity:swivox_ag:acc1:antigravity:gemini".to_string();
        let zombie_key = "antigravity:swivox_ag:acc1:antigravity:claude_gpt".to_string();
        let recent_missing_key = "antigravity:swivox_ag:acc1:antigravity:argon".to_string();
        let removed_acc_key = "antigravity:swivox_ag:deleted:antigravity:gemini".to_string();

        state.groups.insert(
            active_key.clone(),
            store::GroupAlertState {
                label: "Active".to_string(),
                last_seen: now,
                ..Default::default()
            },
        );
        state.groups.insert(
            zombie_key.clone(),
            store::GroupAlertState {
                label: "Zombie".to_string(),
                last_seen: now - (4 * 86_400),
                ..Default::default()
            },
        );
        state.groups.insert(
            recent_missing_key.clone(),
            store::GroupAlertState {
                label: "Recent".to_string(),
                last_seen: now - 3600,
                ..Default::default()
            },
        );
        state.groups.insert(
            removed_acc_key.clone(),
            store::GroupAlertState {
                label: "Removed".to_string(),
                last_seen: now - 60,
                ..Default::default()
            },
        );
        for k in [&active_key, &zombie_key, &recent_missing_key, &removed_acc_key] {
            state
                .scheduler
                .insert(k.clone(), store::IgnitionTargetState::default());
        }

        let valid_accounts: std::collections::HashSet<String> =
            ["swivox_ag:acc1".to_string()].into_iter().collect();
        let mut seen_by_acc = BTreeMap::new();
        seen_by_acc.insert(
            "swivox_ag:acc1".to_string(),
            [active_key.clone()].into_iter().collect(),
        );

        prune_stale_client_state(
            &mut state,
            "antigravity",
            true,
            &valid_accounts,
            &seen_by_acc,
            now,
        );

        assert!(state.groups.contains_key(&active_key));
        assert!(state.groups.contains_key(&recent_missing_key));
        assert!(!state.groups.contains_key(&zombie_key));
        assert!(!state.groups.contains_key(&removed_acc_key));
        assert!(!state.scheduler.contains_key(&zombie_key));
        assert!(!state.scheduler.contains_key(&removed_acc_key));
    }
}
