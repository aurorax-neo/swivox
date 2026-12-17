//! Lamplighter（点灯人）核心协调引擎：已支持客户端（Codex / Antigravity）额度监控、5h 窗口自动点火、趋势曲线、Bark/Webhook 提醒与本地 `/mcp` 服务。

pub mod config;
pub mod ignite;
pub mod mcp;
pub mod notify;
pub mod providers;
pub mod store;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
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
static POLL_CYCLE_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static ENGINE_TOKIO_HANDLE: OnceLock<tokio::runtime::Handle> = OnceLock::new();
static SCHEDULER_WAKE: OnceLock<Arc<tokio::sync::Notify>> = OnceLock::new();
static SNAPSHOT_REVISION: AtomicU64 = AtomicU64::new(1);

fn runtime_cache() -> &'static Mutex<RuntimeCache> {
    RUNTIME_CACHE.get_or_init(|| Mutex::new(RuntimeCache::default()))
}

fn poll_cycle_lock() -> &'static tokio::sync::Mutex<()> {
    POLL_CYCLE_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn scheduler_wake() -> &'static Arc<tokio::sync::Notify> {
    SCHEDULER_WAKE.get_or_init(|| Arc::new(tokio::sync::Notify::new()))
}

/// 返回点灯人内存与持久化状态的单调递增版本号，供 UI 轻量检测后台轮询/点火完成并自动刷新。
pub fn snapshot_revision() -> u64 {
    SNAPSHOT_REVISION.load(Ordering::Acquire)
}

fn bump_snapshot_revision() {
    SNAPSHOT_REVISION.fetch_add(1, Ordering::AcqRel);
}

/// 在用户保存点灯人配置后立即生效：热同步本地 `/mcp` HTTP 监听、唤醒后台调度器并递增快照版本号。
pub fn apply_config_changed(cfg: &LamplighterConfig) {
    if let Some(handle) = ENGINE_TOKIO_HANDLE.get() {
        mcp::sync_mcp_server(handle, cfg.mcp_enabled, &cfg.mcp_listen, &cfg.mcp_key);
    }
    scheduler_wake().notify_one();
    bump_snapshot_revision();
}

/// 使用最新 `cfg` 与持久化 `scheduler` 状态对缓存中的额度组视图做实时重投影，
/// 确保用户切换点火开关、修改起止时段、调整权重或改代理后，无需等待下一轮轮询即可立即反映。
fn reproject_cached_group_with_config(
    g: &mut MonitoredGroupView,
    cfg: &LamplighterConfig,
    cid: &str,
    client_state: &store::LamplighterState,
    now: i64,
) {
    let rule = cfg.provider_rule(&g.provider);
    let has_5h = g.windows.iter().any(|w| w.is_five_hour);
    g.ignite_supported = provider_supports_ignition(&g.provider) && has_5h;
    g.ignite_enabled = g.ignite_supported
        && if is_google_cloudcode_provider(&g.provider) {
            cfg.is_cloudcode_group_ignite_enabled(&g.provider, &g.group_title)
        } else {
            rule.ignite
        };
    g.seven_day_exhausted = g
        .windows
        .iter()
        .any(|w| !w.is_five_hour && w.remaining_percent <= 0.01);
    let ts = client_state
        .scheduler
        .get(&g.group_key)
        .cloned()
        .unwrap_or_default();
    let reset_5h = g
        .windows
        .iter()
        .find(|w| w.is_five_hour)
        .and_then(|w| w.reset_at);
    g.next_ignition_at = if g.ignite_enabled && !g.seven_day_exhausted {
        ignite::compute_next_ignition_due_for_client(cfg, cid, &ts, reset_5h, now)
    } else {
        None
    };
    g.last_ignition_at = (ts.last_success_at > 0).then_some(ts.last_success_at);
    g.last_ignition_model = ts.last_model;
    g.paused_reason = (ts.paused_until > now)
        .then_some(ts.paused_reason)
        .flatten();
    if let Some(&custom) = cfg.account_weights.get(&g.account_key)
        && custom.is_finite()
        && custom > 0.0
    {
        g.weight = custom;
        g.custom_weight = true;
    } else {
        let (_, default_w) =
            config::plan_display_and_default_weight(&g.provider, Some(&g.plan_name));
        g.weight = default_w;
        g.custom_weight = false;
    }
}

/// 从磁盘持久化 `state.json` 还原冷启动阶段的额度窗口读数（供 Gemini 或任意第三方插件在首轮主动轮询前即时渲染）。
fn hydrate_windows_from_persisted_group(
    gs: &store::GroupAlertState,
) -> Vec<providers::QuotaWindowReading> {
    let ordered_ids: Vec<String> = match gs.active_windows {
        Some(ref active) if !active.is_empty() => active.clone(),
        _ => gs.windows.keys().cloned().collect(),
    };
    let mut wins = Vec::new();
    for wid in ordered_ids {
        let Some(ws) = gs.windows.get(&wid) else {
            continue;
        };
        let (short_label, display_label, is_five_hour) =
            providers::window_reading_labels_for_id(&wid);
        wins.push(providers::QuotaWindowReading {
            id: wid,
            short_label,
            display_label,
            is_five_hour,
            remaining_percent: ws.remaining.clamp(0.0, 100.0),
            reset_at: (ws.reset > 0).then_some(ws.reset),
            window_active: None,
        });
    }
    wins
}

/// 按 `OfficialQuota` 的真实窗口时长（分钟）构造冷启动窗口列表，避免把 Free 30 天窗口（43200 分钟）误标为 5h。
fn windows_from_cached_codex_quota(
    q: &crate::official_accounts::OfficialQuota,
) -> Vec<providers::QuotaWindowReading> {
    let mut wins = Vec::new();
    if q.hourly_window_present != Some(false) {
        let mins = q.hourly_window_minutes.filter(|m| *m > 0).unwrap_or(300);
        let (id, short_label, display_label, is_five_hour) =
            providers::classify_window_seconds(mins.saturating_mul(60));
        wins.push(providers::QuotaWindowReading {
            id,
            short_label,
            display_label,
            is_five_hour,
            remaining_percent: f64::from(q.hourly_percentage).clamp(0.0, 100.0),
            reset_at: q.hourly_reset_time,
            window_active: None,
        });
    }
    if q.weekly_window_present != Some(false) {
        let mins = q.weekly_window_minutes.filter(|m| *m > 0).unwrap_or(10_080);
        let (id, short_label, display_label, is_five_hour) =
            providers::classify_window_seconds(mins.saturating_mul(60));
        if !wins.iter().any(|w| w.id == id) {
            wins.push(providers::QuotaWindowReading {
                id,
                short_label,
                display_label,
                is_five_hour,
                remaining_percent: f64::from(q.weekly_percentage).clamp(0.0, 100.0),
                reset_at: q.weekly_reset_time,
                window_active: None,
            });
        }
    }
    wins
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

fn threshold_for_severity(cfg: &LamplighterConfig, sev: u8) -> f64 {
    match sev {
        1 => cfg.notice_threshold,
        2 => cfg.low_threshold,
        3 => cfg.critical_threshold,
        _ => 0.01,
    }
}

fn is_free_or_basic_plan_name(plan_name: &str) -> bool {
    matches!(
        plan_name.trim().to_ascii_lowercase().as_str(),
        "free" | "basic"
    )
}

#[derive(Debug, Clone)]
struct QueuedNotification {
    client_id: String,
    group_key: String,
    label: String,
    note: notify::OutboundNotification,
}

#[derive(Debug, Clone)]
struct WindowEvalOutcome {
    record_history: bool,
    notifications: Vec<notify::OutboundNotification>,
}

/// 评估账号订阅套餐变化：
/// - 若本轮上游未给出权威套餐（如 `loadCodeAssist` 瞬时失败或省略 `paidTier`），绝不触发套餐变更或回落 Free；
/// - 付费套餐降级至 `Free`/`Basic` 须连续 3 轮且跨度 >= 10 分钟确认，常规套餐切换须连续 2 轮确认，杜绝偶发抖动误报。
#[allow(clippy::too_many_arguments)]
fn evaluate_account_plan_change(
    state: &mut store::LamplighterState,
    cid: &str,
    account_key: &str,
    base_label: &str,
    live_plan_name: &str,
    has_authoritative_plan: bool,
    now: i64,
    pending_notifications: &mut Vec<QueuedNotification>,
) -> bool {
    if !has_authoritative_plan || live_plan_name.trim().is_empty() {
        return false;
    }
    let pt = state.plans.entry(account_key.to_string()).or_default();
    if pt.plan.is_empty() {
        pt.plan = live_plan_name.to_string();
        pt.checked_at = now;
        pt.pending_plan.clear();
        pt.pending_plan_hits = 0;
        pt.pending_plan_since = 0;
        return false;
    }
    if pt.plan == live_plan_name {
        pt.checked_at = now;
        pt.pending_plan.clear();
        pt.pending_plan_hits = 0;
        pt.pending_plan_since = 0;
        return false;
    }

    if pt.pending_plan == live_plan_name {
        pt.pending_plan_hits = pt.pending_plan_hits.saturating_add(1);
    } else {
        pt.pending_plan = live_plan_name.to_string();
        pt.pending_plan_hits = 1;
        pt.pending_plan_since = now;
    }

    let is_downgrade_to_free =
        is_free_or_basic_plan_name(live_plan_name) && !is_free_or_basic_plan_name(&pt.plan);
    let confirmed = if is_downgrade_to_free {
        pt.pending_plan_hits >= 3 && now - pt.pending_plan_since >= 600
    } else {
        pt.pending_plan_hits >= 2
    };
    if !confirmed {
        return false;
    }

    let old_plan = pt.plan.clone();
    pt.plan = live_plan_name.to_string();
    pt.checked_at = now;
    pt.pending_plan.clear();
    pt.pending_plan_hits = 0;
    pt.pending_plan_since = 0;

    store::append_client_event_record(
        cid,
        &LamplighterEventRecord {
            timestamp: now,
            group_key: account_key.to_string(),
            kind: "plan_change".to_string(),
            level: "info".to_string(),
            label: base_label.to_string(),
            message: format!("{base_label} 套餐变更：{old_plan} → {live_plan_name}"),
            detail: None,
        },
    );
    pending_notifications.push(QueuedNotification {
        client_id: cid.to_string(),
        group_key: account_key.to_string(),
        label: base_label.to_string(),
        note: notify::OutboundNotification {
            kind: "plan".to_string(),
            priority: "high",
            title: format!("🎫 {base_label} · 套餐 {old_plan} → {live_plan_name}"),
            body: "该账号的额度提醒基线已按新套餐重新开始。".to_string(),
            jump_url: None,
        },
    });
    true
}

/// 评估单个额度窗口的最新读数并推进状态机：
/// 1. 过滤落后副本回跳（命中已结束周期 `ended_reset` 或 `reset_at` 回退 > 5 分钟），既拦截假跌落告警，也拦截随后的假恢复告警；
/// 2. 识别未启动的滑动占位窗口，绝不将每次 +5 分钟时钟滑动误判为周期重置或触发恢复/重置提醒；
/// 3. 仅在窗口真实发生额度回升时发送 `✅ 已恢复`；
/// 4. 对处于阈值 ±2% 边缘区且单轮跌幅 < 3% 的读数执行连续 2 轮确认，消除上游多副本 ±1% 抖动误报；
/// 5. 窗口临近重置（5h <= 10 分钟 / 7d <= 30 分钟，且未耗尽）时静默推进基线，不发无意义的临期提醒；
/// 6. 瞬时缺失 `reset_at`（如 `claude_gpt` 过期边界）时若原周期尚未到期则保留 `ws.reset` 锚点不归零。
fn evaluate_window_reading(
    cfg: &LamplighterConfig,
    gs: &mut store::GroupAlertState,
    w: &providers::QuotaWindowReading,
    full_label: &str,
    all_lines: &[String],
    plan_rebased: bool,
    now: i64,
) -> WindowEvalOutcome {
    let mut notifications = Vec::new();
    let sev = severity_for_remaining(cfg, w.remaining_percent);
    let is_first = !gs.windows.contains_key(&w.id);
    let ws = gs.windows.entry(w.id.clone()).or_default();

    if is_first || ws.rebase || plan_rebased {
        ws.remaining = w.remaining_percent;
        ws.reset = w.reset_at.unwrap_or(0);
        ws.read_at = now;
        ws.notified_severity = sev;
        ws.exhausted = sev >= 4;
        ws.rebase = false;
        ws.bounce_readings = 0;
        ws.bounce_since = 0;
        ws.pending_severity = 0;
        ws.pending_severity_hits = 0;
        return WindowEvalOutcome {
            record_history: true,
            notifications,
        };
    }

    let prev_rst = ws.reset;
    let new_rst = w.reset_at.unwrap_or(0);

    // 1. 落后副本回跳保护：命中刚结束的旧周期（±60s），或重置时间大幅回退（> 5 分钟）
    let hit_ended_reset =
        new_rst > 0 && ws.ended_reset > 0 && (new_rst - ws.ended_reset).abs() <= 60 && new_rst > now;
    let backward_reset_jump = prev_rst > 0 && new_rst > 0 && new_rst < prev_rst - 300;
    if hit_ended_reset || backward_reset_jump {
        ws.bounce_readings = ws.bounce_readings.saturating_add(1);
        if ws.bounce_since == 0 {
            ws.bounce_since = now;
        }
        // 若连续 3 轮且持续 >= 10 分钟稳定返回较早的新重置锚点，则视为上游真实回调，静默重建基线避免卡死
        if ws.bounce_readings >= 3 && now - ws.bounce_since >= 600 {
            ws.remaining = w.remaining_percent;
            ws.reset = new_rst;
            ws.read_at = now;
            ws.ended_reset = 0;
            ws.notified_severity = sev;
            ws.exhausted = sev >= 4;
            ws.bounce_readings = 0;
            ws.bounce_since = 0;
            ws.pending_severity = 0;
            ws.pending_severity_hits = 0;
            return WindowEvalOutcome {
                record_history: true,
                notifications,
            };
        }
        return WindowEvalOutcome {
            record_history: false,
            notifications,
        };
    }
    ws.bounce_readings = 0;
    ws.bounce_since = 0;

    // 2. 未启动滑动占位检测（例如 Free 7d 或夜间 5h 窗口满额随钟每轮 +300s 漂移）
    let dt_since_last = (now - ws.read_at).max(0);
    let drifted_with_clock = prev_rst > 0
        && new_rst > prev_rst
        && dt_since_last >= 30
        && ((new_rst - prev_rst) - dt_since_last).abs() <= 60;
    let is_rolling_idle = ws.remaining >= 99.5
        && w.remaining_percent >= 99.5
        && prev_rst > now + 120
        && (w.window_active == Some(false) || drifted_with_clock);

    // 3. 真实周期重置判定（排除单纯随钟滑动或无额度恢复的轻微时钟偏移）
    let prev_rem = ws.remaining;
    let prev_cycle_expired = prev_rst > 0 && prev_rst <= now + 120;
    let reset_advanced = !is_rolling_idle
        && prev_rst > 0
        && new_rst > prev_rst + 60
        && (prev_cycle_expired
            || w.remaining_percent >= prev_rem + 5.0
            || (prev_rem < 95.0 && w.remaining_percent >= 98.0));
    let expired_cleared_to_full = !is_rolling_idle
        && prev_cycle_expired
        && new_rst == 0
        && prev_rem < 98.0
        && w.remaining_percent >= 98.0;
    let remaining_rebounded = prev_rem + 20.0 < w.remaining_percent && w.remaining_percent >= 95.0;
    let cycle_reset = reset_advanced || expired_cleared_to_full || remaining_rebounded;

    if cycle_reset {
        let was_exhausted = ws.exhausted;
        ws.ended_reset = prev_rst;
        ws.notified_severity = sev;
        ws.exhausted = sev >= 4;
        ws.pending_severity = 0;
        ws.pending_severity_hits = 0;

        let rec_mode = if w.is_five_hour {
            cfg.recovery_notify.five_hour.as_str()
        } else {
            cfg.recovery_notify.seven_day.as_str()
        };
        let actually_recovered = w.remaining_percent > prev_rem + 2.0
            && (w.remaining_percent >= 90.0 || w.remaining_percent >= prev_rem + 15.0);
        let should_notify = actually_recovered
            && match rec_mode {
                "all" => prev_rem < 99.5,
                "after_exhausted" => was_exhausted,
                _ => false,
            };
        if should_notify {
            let mut body_lines = vec![format!(
                "上周期剩余：{} {}",
                w.short_label,
                notify::format_remaining_pct_label(prev_rem)
            )];
            body_lines.extend(all_lines.iter().cloned());
            notifications.push(notify::OutboundNotification {
                kind: "recovery".to_string(),
                priority: "normal",
                title: format!("✅ {full_label} · {} 已恢复", w.short_label),
                body: body_lines.join("\n"),
                jump_url: None,
            });
        }
    } else if sev > ws.notified_severity {
        let imminent_secs = if sev >= 4 {
            120
        } else if w.is_five_hour {
            600
        } else {
            1800
        };
        let reset_imminent = new_rst > now && (new_rst - now) <= imminent_secs;

        let crossed_th = threshold_for_severity(cfg, sev);
        let jitter_margin = if sev >= 4 {
            0.0
        } else {
            2.0_f64.min(crossed_th * 0.25)
        };
        let clear_of_jitter = sev >= 4
            || (crossed_th - w.remaining_percent) >= jitter_margin
            || (prev_rem - w.remaining_percent) >= 3.0;

        let should_confirm_now = if reset_imminent {
            ws.notified_severity = sev;
            if sev >= 4 {
                ws.exhausted = true;
            }
            ws.pending_severity = 0;
            ws.pending_severity_hits = 0;
            false
        } else if clear_of_jitter {
            true
        } else {
            if ws.pending_severity > 0 && sev >= ws.pending_severity {
                ws.pending_severity_hits = ws.pending_severity_hits.saturating_add(1);
                ws.pending_severity = ws.pending_severity.max(sev);
            } else {
                ws.pending_severity = sev;
                ws.pending_severity_hits = 1;
            }
            ws.pending_severity_hits >= 2
        };

        if should_confirm_now {
            ws.notified_severity = sev;
            if sev >= 4 {
                ws.exhausted = true;
            }
            ws.pending_severity = 0;
            ws.pending_severity_hits = 0;
            let emoji = if sev == 1 { "🟡" } else { "🔴" };
            let prio = if sev >= 3 { "high" } else { "normal" };
            let dur = w
                .reset_at
                .filter(|r| *r > 0)
                .map(|r| format!(" | {}", notify::compact_duration_label(r - now, false)))
                .unwrap_or_default();
            notifications.push(notify::OutboundNotification {
                kind: "quota".to_string(),
                priority: prio,
                title: format!(
                    "{emoji} {full_label} · {} {}{dur}",
                    w.short_label,
                    notify::format_remaining_pct_label(w.remaining_percent)
                ),
                body: all_lines.join("\n"),
                jump_url: None,
            });
        }
    } else {
        ws.pending_severity = 0;
        ws.pending_severity_hits = 0;
    }

    // 4. 重置前提醒：跳过未启动滑动占位窗口，并放宽 dedup 容差避免时钟微漂重复推送
    if !is_rolling_idle
        && w.window_active != Some(false)
        && let Some(rst) = w.reset_at.filter(|r| *r > now)
    {
        let lead = if w.is_five_hour { 3600 } else { 86_400 };
        let dedup_tol = if w.is_five_hour { 1800 } else { 43_200 };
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
        if remind_ok && rst - now <= lead && (ws.reset_notice_sent_for - rst).abs() > dedup_tol {
            ws.reset_notice_sent_for = rst;
            notifications.push(notify::OutboundNotification {
                kind: "reminder".to_string(),
                priority: "normal",
                title: format!("⏰ {full_label} · {} 重置提醒", w.short_label),
                body: all_lines.join("\n"),
                jump_url: None,
            });
        }
    }

    ws.remaining = w.remaining_percent;
    if new_rst > 0 || cycle_reset || prev_rst <= now {
        ws.reset = new_rst;
    }
    ws.read_at = now;

    WindowEvalOutcome {
        record_history: true,
        notifications,
    }
}

/// 点火确认后原地更新窗口基线：仅当某窗口确实进入新周期时才重置其 `notified_severity`，
/// 避免同周期内 `seven-day` 因副本抖动被降级为 `sev=0` 导致下一轮重复触发低额度提醒。
fn apply_post_ignition_window_refresh(
    cfg: &LamplighterConfig,
    gs: &mut store::GroupAlertState,
    windows: &[providers::QuotaWindowReading],
    now: i64,
) {
    for w in windows {
        let is_first = !gs.windows.contains_key(&w.id);
        let ws = gs.windows.entry(w.id.clone()).or_default();
        let prev_rst = ws.reset;
        let new_rst = w.reset_at.unwrap_or(0);
        let sev = severity_for_remaining(cfg, w.remaining_percent);
        let new_cycle = is_first
            || (prev_rst > 0 && new_rst > prev_rst + 60)
            || (ws.remaining + 20.0 < w.remaining_percent && w.remaining_percent >= 95.0);

        if new_cycle {
            if prev_rst > 0 {
                ws.ended_reset = prev_rst;
            }
            ws.notified_severity = sev;
            ws.exhausted = sev >= 4;
            ws.pending_severity = 0;
            ws.pending_severity_hits = 0;
        } else {
            ws.notified_severity = ws.notified_severity.max(sev);
            if sev >= 4 {
                ws.exhausted = true;
            }
        }
        ws.remaining = w.remaining_percent;
        if new_rst > 0 || new_cycle || prev_rst <= now {
            ws.reset = new_rst;
        }
        ws.read_at = now;
    }
}

fn describe_cred_effective_proxy(cred: &providers::UnifiedCredential) -> String {
    match providers::resolve_effective_ignition_proxy_spec(cred) {
        Some(s) => crate::network_proxies::redact_proxy_url_for_display(&s),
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
                if !cfg.provider_rule(&g.provider).monitor {
                    continue;
                }
                // 实时刷新每个账号当前解析出的点火代理描述与最新配置投影（开关/时段/权重变更即时生效）
                if let Some((cred, _)) = all_creds.iter().find(|(c, _)| c.account_key == g.account_key) {
                    g.effective_proxy = describe_cred_effective_proxy(cred);
                }
                reproject_cached_group_with_config(&mut g, &cfg, cid, &client_state, now);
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
                    wins = windows_from_cached_codex_quota(q);
                }
            } else if let Some(ref pid) = cred.plugin_id
                && pid != "codex"
                && cred.source_kind != "swivox_ag"
                && let Some(cached_groups) =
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
            if cred.source_kind == "swivox_ag" || cred.provider == "antigravity" {
                let cached_q = crate::antigravity::load_antigravity_state()
                    .accounts
                    .into_iter()
                    .find(|a| a.id == cred.raw_account_id)
                    .and_then(|a| a.quota);
                if let Some(ref q) = cached_q
                    && !q.groups.is_empty()
                {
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
                        let has_5h = gwins.iter().any(|w| w.is_five_hour);
                        let ignite_allowed = has_5h
                            && cfg.is_cloudcode_group_ignite_enabled(
                                &cred.provider,
                                &grp.display_name,
                            );
                        let ts = client_state
                            .scheduler
                            .get(&sub_gkey)
                            .cloned()
                            .unwrap_or_default();
                        let reset_5h = gwins.iter().find(|w| w.is_five_hour).and_then(|w| w.reset_at);
                        let next_ig = if ignite_allowed && !grp.weekly_exhausted {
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
                            ignite_supported: has_5h,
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

            if wins.is_empty()
                && let Some(persisted) = client_state.groups.get(&gkey)
            {
                wins = hydrate_windows_from_persisted_group(persisted);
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
    let prev_verified_model = store::load_client_state(&client_id)
        .scheduler
        .get(group_key)
        .and_then(|ts| ts.last_model.clone());

    let group_title = provider_display_title(&target_cred.provider);
    let cached_group_label = runtime_cache().lock().ok().and_then(|cache| {
        cache
            .groups_by_client
            .get(&client_id)
            .and_then(|list| list.iter().find(|g| g.group_key == group_key))
            .map(|g| g.group_title.clone())
            .filter(|s| !s.trim().is_empty())
    });
    let group_label: String = if let Some(lbl) = cached_group_label {
        lbl
    } else if group_key.ends_with(":claude_gpt") {
        "Claude / GPT".to_string()
    } else if group_key.ends_with(":argon") {
        "Gemini 4 Argon".to_string()
    } else if is_google_cloudcode_provider(&target_cred.provider) {
        "Gemini".to_string()
    } else {
        group_title
    };
    let display_full_label = if is_google_cloudcode_provider(&target_cred.provider) {
        format!("{disp_label} · {group_label}")
    } else {
        disp_label.clone()
    };

    let req_ts = Utc::now().timestamp();
    match ignite::execute_ignition_once(
        &cfg,
        &mut target_cred,
        group_key,
        &group_label,
        prev_verified_model.as_deref(),
    )
    .await
    {
        Ok(res) => {
            let _cycle_guard = poll_cycle_lock().lock().await;
            let mut state = store::load_client_state(&client_id);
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
                    }
                    apply_post_ignition_window_refresh(&cfg, gs, &rg.windows, finish_now);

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

                let cold_seed = runtime_cache()
                    .lock()
                    .ok()
                    .and_then(|c| c.groups_by_client.get(&client_id).cloned())
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| {
                        get_lamplighter_snapshot_for_client(Some(&client_id), 24).groups
                    });

                if let Ok(mut cache) = runtime_cache().lock() {
                    let base = cache
                        .groups_by_client
                        .get(&client_id)
                        .filter(|v| !v.is_empty())
                        .unwrap_or(&cold_seed);
                    // 原位替换该账号的额度组卡片，保持 UI 顺序稳定不跳到底部；冷启动时一并注入内存缓存
                    let insert_pos = base
                        .iter()
                        .position(|v| v.account_key == target_cred.account_key)
                        .unwrap_or(base.len());
                    let mut updated = Vec::with_capacity(base.len() + refreshed_views.len());
                    let mut inserted = false;
                    for (idx, item) in base.iter().enumerate() {
                        if idx == insert_pos && !inserted {
                            updated.extend(refreshed_views.clone());
                            inserted = true;
                        }
                        if item.account_key != target_cred.account_key {
                            updated.push(item.clone());
                        }
                    }
                    if !inserted {
                        updated.extend(refreshed_views);
                    }
                    cache.groups_by_client.insert(client_id.clone(), updated);
                    cache.last_poll_by_client.insert(client_id.clone(), finish_now);
                }
            }

            let _ = store::save_client_state(&client_id, &state);
            bump_snapshot_revision();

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
    let mut client_state = store::load_client_state(&cred.client_id);
    if let Some(gs) = client_state.groups.get_mut(&gkey) {
        gs.last_seen = now;
        for w in &windows {
            let ws = gs.windows.entry(w.id.clone()).or_default();
            ws.remaining = w.remaining_percent;
            if let Some(rst) = w.reset_at.filter(|r| *r > 0) {
                ws.reset = rst;
            }
            ws.read_at = now;
        }
        let _ = store::save_client_state(&cred.client_id, &client_state);
    }
    if let Ok(mut cache) = runtime_cache().lock() {
        cache.last_passive_at.insert(cred.account_key.clone(), now);
        if let Some(groups) = cache.groups_by_client.get_mut(&cred.client_id) {
            for g in groups
                .iter_mut()
                .filter(|g| g.account_key == cred.account_key)
            {
                for pw in &windows {
                    if let Some(existing) = g.windows.iter_mut().find(|ew| ew.id == pw.id) {
                        existing.remaining_percent = pw.remaining_percent;
                        if pw.reset_at.is_some() {
                            existing.reset_at = pw.reset_at;
                        }
                    }
                }
                g.last_updated_at = now;
            }
        }
    }
    bump_snapshot_revision();
    bump_snapshot_revision();
}

async fn run_poll_and_ignition_cycle_for_client(
    client_filter: Option<&str>,
    force_active: bool,
) -> anyhow::Result<()> {
    let _cycle_guard = poll_cycle_lock().lock().await;
    let cfg = store::load_config();
    if !cfg.enabled && !force_active {
        return Ok(());
    }

    let synced_clients = crate::plugin_runner::sync_enabled_plugins_lamplighter_accounts().await;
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
    let mut pending_notifications: Vec<QueuedNotification> = Vec::new();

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
                                pending_notifications.push(QueuedNotification {
                                    client_id: cid.to_string(),
                                    group_key: cred.account_key.clone(),
                                    label: base_label.clone(),
                                    note: notify::OutboundNotification {
                                        kind: "credential_ok".to_string(),
                                        priority: "normal",
                                        title: format!("✅ {base_label} 凭证已恢复"),
                                        body: "额度查询已恢复正常。".to_string(),
                                        jump_url: None,
                                    },
                                });
                            }
                            *ct = store::CredentialTrackState::default();
                        }
                    }

                    let live_raw_plan = raw_groups
                        .iter()
                        .find_map(|g| g.detected_plan.clone())
                        .filter(|s| !s.trim().is_empty());
                    let has_authoritative_plan = live_raw_plan.is_some();
                    let live_plan_name = live_raw_plan
                        .as_deref()
                        .map(|raw| {
                            providers::resolve_account_plan_and_weight(
                                &cfg,
                                &cred.account_key,
                                &cred.provider,
                                Some(raw),
                            )
                            .0
                        })
                        .unwrap_or_default();
                    let plan_rebased = evaluate_account_plan_change(
                        &mut state,
                        cid,
                        &cred.account_key,
                        &base_label,
                        &live_plan_name,
                        has_authoritative_plan,
                        now,
                        &mut pending_notifications,
                    );
                    let display_raw_plan = state
                        .plans
                        .get(&cred.account_key)
                        .map(|p| p.plan.clone())
                        .filter(|s| !s.trim().is_empty())
                        .or(live_raw_plan)
                        .or_else(|| cred.cached_plan.clone());
                    let (plan_name, weight, custom_weight) =
                        providers::resolve_account_plan_and_weight(
                            &cfg,
                            &cred.account_key,
                            &cred.provider,
                            display_raw_plan.as_deref(),
                        );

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
                            let eval = evaluate_window_reading(
                                &cfg,
                                gs,
                                w,
                                &full_label,
                                &all_lines,
                                plan_rebased,
                                now,
                            );
                            if eval.record_history {
                                store::append_client_history_sample(
                                    cid,
                                    now,
                                    &gkey,
                                    &w.id,
                                    w.remaining_percent,
                                    w.reset_at,
                                    "active",
                                );
                            }
                            for note in eval.notifications {
                                pending_notifications.push(QueuedNotification {
                                    client_id: cid.to_string(),
                                    group_key: gkey.clone(),
                                    label: full_label.clone(),
                                    note,
                                });
                            }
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
                                        apply_post_ignition_window_refresh(
                                            &cfg,
                                            gs,
                                            &refreshed_grp.windows,
                                            now,
                                        );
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
                                        pending_notifications.push(QueuedNotification {
                                            client_id: cid.to_string(),
                                            group_key: gkey.clone(),
                                            label: full_label.clone(),
                                            note: notify::OutboundNotification {
                                                kind: "circuit".to_string(),
                                                priority: "high",
                                                title: format!("⚠️ {full_label} 自动点火已暂停"),
                                                body: format!(
                                                    "连续或高风险错误触发保护，暂停自动重试至 {clock}。\n{summary}"
                                                ),
                                                jump_url: None,
                                            },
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
                            pending_notifications.push(QueuedNotification {
                                client_id: cid.to_string(),
                                group_key: cred.account_key.clone(),
                                label: base_label.clone(),
                                note: notify::OutboundNotification {
                                    kind: "credential".to_string(),
                                    priority: "high",
                                    title: format!("🔑 {base_label} 凭证失效"),
                                    body: format!(
                                        "{}\n来源：额度查询\n重新登录或刷新凭证后将自动恢复。",
                                        ct.summary
                                    ),
                                    jump_url: None,
                                },
                            });
                        }
                    }
                }
            }
        }

        let accounts_synced = synced_clients.contains(cid) || !valid_account_keys.is_empty();
        prune_stale_client_state(
            &mut state,
            cid,
            cfg.provider_rule(cid).monitor,
            accounts_synced,
            &valid_account_keys,
            &seen_groups_by_account,
            now,
        );

        if cid == "codex" {
            let reset_msgs = notify::poll_did_codex_reset(&cfg, &mut state.codex_reset).await;
            for note in reset_msgs {
                pending_notifications.push(QueuedNotification {
                    client_id: cid.to_string(),
                    group_key: "codex:global".to_string(),
                    label: "Codex".to_string(),
                    note,
                });
            }
        }

        let _ = store::save_client_state(cid, &state);
        if let Ok(mut cache) = runtime_cache().lock() {
            // 按 canonical 账号顺序合并保留项与本轮刷新项，避免部分跳过或刷新后卡片顺序漂移。
            let account_rank: std::collections::HashMap<String, usize> = all_creds
                .iter()
                .filter(|(c, _)| &c.client_id == cid)
                .enumerate()
                .map(|(i, (c, _))| (c.account_key.clone(), i))
                .collect();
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
            merged.sort_by_key(|v| {
                account_rank
                    .get(&v.account_key)
                    .copied()
                    .unwrap_or(usize::MAX)
            });
            if !merged.is_empty() || valid_account_keys.is_empty() {
                cache.groups_by_client.insert(cid.to_string(), merged);
            }
            cache.last_poll_by_client.insert(cid.to_string(), now);
            cache.next_poll_by_client.insert(cid.to_string(), next_poll);
        }
    }
    bump_snapshot_revision();

    for queued in &pending_notifications {
        let level = if queued.note.priority == "high" {
            "warn"
        } else {
            "info"
        };
        if queued.note.kind != "plan" {
            store::append_client_event_record(
                &queued.client_id,
                &LamplighterEventRecord {
                    timestamp: now,
                    group_key: queued.group_key.clone(),
                    kind: queued.note.kind.clone(),
                    level: level.to_string(),
                    label: queued.label.clone(),
                    message: queued.note.title.clone(),
                    detail: (!queued.note.body.trim().is_empty())
                        .then(|| queued.note.body.replace('\n', " · ")),
                },
            );
        }
        let delivery = if cfg.notifications_configured() {
            match notify::send_notification(&cfg, &queued.note).await {
                Ok(()) => "sent".to_string(),
                Err(err) => format!("failed: {err}"),
            }
        } else {
            "skipped_unconfigured".to_string()
        };
        let _ = crate::diagnostic_log::append_diagnostic_log(
            "lamplighter.notify",
            serde_json::json!({
                "clientId": queued.client_id,
                "groupKey": queued.group_key,
                "kind": queued.note.kind,
                "priority": queued.note.priority,
                "title": queued.note.title,
                "delivery": delivery,
            }),
        );
    }

    Ok(())
}

const STALE_GROUP_PRUNE_SECS: i64 = 3 * 86_400;

/// 清理已移除账号的持久化残留，以及活跃账号连续 3 天未被上游返回的僵尸分组（如上游禁用 `claude_gpt` 后残留的历史项）。
/// 当插件子进程瞬时未完成账号同步且 `valid_account_keys` 为空时，跳过账号移除清理，防止误删持久化告警基线。
fn prune_stale_client_state(
    state: &mut store::LamplighterState,
    cid: &str,
    monitor_enabled: bool,
    accounts_synced: bool,
    valid_account_keys: &std::collections::HashSet<String>,
    seen_groups_by_account: &BTreeMap<String, std::collections::HashSet<String>>,
    now: i64,
) {
    let allow_account_removal_prune =
        monitor_enabled && (accounts_synced || !valid_account_keys.is_empty());
    let mut stale_group_keys: Vec<String> = Vec::new();
    for (gkey, gs) in &state.groups {
        let matched_valid_acc = valid_account_keys
            .iter()
            .find(|acc_key| gkey.starts_with(&format!("{cid}:{acc_key}:")));
        let should_prune = match matched_valid_acc {
            None => allow_account_removal_prune,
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
    if allow_account_removal_prune {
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

    let max_sleep = poll_int.max(10);
    if special_events.is_empty() {
        return ((regular_poll - now).clamp(10, max_sleep) as u64, None);
    }

    special_events.sort_by_key(|(t, _)| *t);
    let earliest = special_events[0].0;
    if regular_poll - earliest <= 15 {
        return ((regular_poll - now).clamp(10, max_sleep) as u64, None);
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
    ((wake_at - now).clamp(10, max_sleep) as u64, target_client)
}

async fn run_poll_and_ignition_cycle(force_active: bool) -> anyhow::Result<()> {
    run_poll_and_ignition_cycle_for_client(None, force_active).await
}

/// 启动全局单例 Lamplighter 后台调度守护（整点对齐轮询 + 聚合单次过期后探针 + 单客户端定向点火唤醒 + MCP 服务热同步）。
pub fn ensure_lamplighter_engine_started(handle: tokio::runtime::Handle) {
    let _ = ENGINE_TOKIO_HANDLE.set(handle.clone());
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
    let wake = scheduler_wake().clone();

    handle.spawn(async move {
        // 启动后延迟 3 秒执行首次静默同步，既不阻塞 UI 首帧渲染，又能让各独立插件快速加载实时额度
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(3)) => {}
            _ = wake.notified() => {}
        }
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
                .unwrap_or((cfg.poll_interval_seconds.max(60), None));

            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(sleep_secs)) => {
                    if store::load_config().enabled {
                        let _ = run_poll_and_ignition_cycle_for_client(target_client.as_deref(), false).await;
                    }
                }
                _ = wake.notified() => {
                    // 配置发生保存变更：立即重跑循环头部同步 MCP 与最新唤醒计划
                }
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

    fn make_win(
        id: &str,
        short: &str,
        is_5h: bool,
        rem: f64,
        rst: Option<i64>,
        active: Option<bool>,
    ) -> providers::QuotaWindowReading {
        providers::QuotaWindowReading {
            id: id.to_string(),
            short_label: short.to_string(),
            display_label: short.to_string(),
            is_five_hour: is_5h,
            remaining_percent: rem,
            reset_at: rst,
            window_active: active,
        }
    }

    #[test]
    fn rejects_backward_reset_stale_replica_without_false_drop_or_false_recovery() {
        // 复现 2026-12-06 23:10 -> 23:15 真实事故：落后副本返回 5 天前的旧 reset_at 与 41.4%，随后恢复新 reset_at 与 95.45%
        let cfg = LamplighterConfig::default();
        let mut gs = store::GroupAlertState::default();
        let base_t = 1_796_569_500;
        let fresh_rst = base_t + 6 * 86_400;
        let stale_rst = base_t + 2 * 86_400;

        let w0 = make_win("seven-day", "7d", false, 97.44, Some(fresh_rst), None);
        let r0 = evaluate_window_reading(&cfg, &mut gs, &w0, "Antigravity#U · Gemini", &[], false, base_t);
        assert!(r0.record_history && r0.notifications.is_empty());

        // 落后副本回跳（新 reset 比当前旧 4 天，余量骤降至 41.4%）-> 彻底拦截，不入历史、不发低额告警、不篡改基线
        let w_stale = make_win("seven-day", "7d", false, 41.40, Some(stale_rst), None);
        let r1 = evaluate_window_reading(
            &cfg,
            &mut gs,
            &w_stale,
            "Antigravity#U · Gemini",
            &[],
            false,
            base_t + 300,
        );
        assert!(!r1.record_history);
        assert!(r1.notifications.is_empty());
        assert_eq!(gs.windows["seven-day"].reset, fresh_rst);
        assert_eq!(gs.windows["seven-day"].notified_severity, 0);

        // 下一轮恢复正常副本 -> 也不会触发假恢复告警
        let w_back = make_win("seven-day", "7d", false, 95.45, Some(fresh_rst), None);
        let r2 = evaluate_window_reading(
            &cfg,
            &mut gs,
            &w_back,
            "Antigravity#U · Gemini",
            &[],
            false,
            base_t + 600,
        );
        assert!(r2.record_history);
        assert!(r2.notifications.is_empty());

        // 若上游确实连续 3 轮 >= 10 分钟稳定返回更早的新锚点，则静默重建基线不卡死
        for step in 1..=3 {
            let t = base_t + 900 + (step - 1) * 300;
            let res = evaluate_window_reading(
                &cfg,
                &mut gs,
                &w_stale,
                "Antigravity#U · Gemini",
                &[],
                false,
                t,
            );
            assert!(res.notifications.is_empty());
            if step < 3 {
                assert!(!res.record_history);
            } else {
                assert!(res.record_history);
                assert_eq!(gs.windows["seven-day"].reset, stale_rst);
            }
        }
    }

    #[test]
    fn ignores_rolling_idle_reset_drift_and_same_remaining_clock_shift() {
        let mut cfg = LamplighterConfig::default();
        cfg.recovery_notify.seven_day = "all".to_string();
        let mut gs = store::GroupAlertState::default();
        let base_t = 1_797_140_000;

        // 1. Free 7d 满额随钟每 5 分钟滑动 +300s：不触发 cycle_reset，不覆盖 ended_reset
        let w0 = make_win("seven-day", "7d", false, 100.0, Some(base_t + 7 * 86_400), None);
        evaluate_window_reading(&cfg, &mut gs, &w0, "Antigravity#Free · Gemini", &[], false, base_t);
        for i in 1..=4 {
            let t = base_t + i * 300;
            let wi = make_win("seven-day", "7d", false, 100.0, Some(t + 7 * 86_400), None);
            let res = evaluate_window_reading(
                &cfg,
                &mut gs,
                &wi,
                "Antigravity#Free · Gemini",
                &[],
                false,
                t,
            );
            assert!(res.notifications.is_empty());
            assert_eq!(gs.windows["seven-day"].ended_reset, 0);
        }

        // 2. 活跃窗口余量仍为 45% 时 reset_at 轻微前移 +120s：不误判为恢复，也不重复报警
        let mut gs_active = store::GroupAlertState::default();
        let rst = base_t + 3 * 86_400;
        let wa0 = make_win("seven-day", "7d", false, 45.0, Some(rst), None);
        evaluate_window_reading(&cfg, &mut gs_active, &wa0, "Antigravity#Pro · Gemini", &[], false, base_t);
        assert_eq!(gs_active.windows["seven-day"].notified_severity, 1);

        let wa1 = make_win("seven-day", "7d", false, 45.0, Some(rst + 120), None);
        let res1 = evaluate_window_reading(
            &cfg,
            &mut gs_active,
            &wa1,
            "Antigravity#Pro · Gemini",
            &[],
            false,
            base_t + 300,
        );
        assert!(res1.notifications.is_empty());
        assert_eq!(gs_active.windows["seven-day"].notified_severity, 1);
    }

    #[test]
    fn debounces_marginal_replica_jitter_while_immediately_alerting_real_drops() {
        let cfg = LamplighterConfig::default(); // 50 / 20 / 10
        let mut gs = store::GroupAlertState::default();
        let base_t = 1_797_140_000;
        let rst = base_t + 14_000;

        // 初始 50.5%
        evaluate_window_reading(
            &cfg,
            &mut gs,
            &make_win("five-hour", "5h", true, 50.5, Some(rst), Some(true)),
            "Antigravity#P · Gemini",
            &[],
            false,
            base_t,
        );

        // 单轮边缘抖动 50.5% -> 49.6%（跌幅 0.9% < 3% 且距 50% 仅 0.4% < 2%）-> 暂缓不报
        let r_dip = evaluate_window_reading(
            &cfg,
            &mut gs,
            &make_win("five-hour", "5h", true, 49.6, Some(rst), Some(true)),
            "Antigravity#P · Gemini",
            &[],
            false,
            base_t + 300,
        );
        assert!(r_dip.notifications.is_empty());

        // 下一轮副本回弹回 50.4% -> 彻底消除误报
        let r_bounce = evaluate_window_reading(
            &cfg,
            &mut gs,
            &make_win("five-hour", "5h", true, 50.4, Some(rst), Some(true)),
            "Antigravity#P · Gemini",
            &[],
            false,
            base_t + 600,
        );
        assert!(r_bounce.notifications.is_empty());
        assert_eq!(gs.windows["five-hour"].pending_severity, 0);

        // 连续 2 轮确认跌破 50%（49.6% -> 49.4%）-> 第 2 轮确认发送通知
        let r_c1 = evaluate_window_reading(
            &cfg,
            &mut gs,
            &make_win("five-hour", "5h", true, 49.6, Some(rst), Some(true)),
            "Antigravity#P · Gemini",
            &[],
            false,
            base_t + 900,
        );
        assert!(r_c1.notifications.is_empty());
        let r_c2 = evaluate_window_reading(
            &cfg,
            &mut gs,
            &make_win("five-hour", "5h", true, 49.4, Some(rst), Some(true)),
            "Antigravity#P · Gemini",
            &[],
            false,
            base_t + 1200,
        );
        assert_eq!(r_c2.notifications.len(), 1);
        assert_eq!(r_c2.notifications[0].kind, "quota");

        // 快速真实消耗 20.77% -> 16.51% -> 立即告警不延迟
        evaluate_window_reading(
            &cfg,
            &mut gs,
            &make_win("five-hour", "5h", true, 20.77, Some(rst), Some(true)),
            "Antigravity#P · Gemini",
            &[],
            false,
            base_t + 1500,
        );
        let r_fast = evaluate_window_reading(
            &cfg,
            &mut gs,
            &make_win("five-hour", "5h", true, 16.51, Some(rst), Some(true)),
            "Antigravity#P · Gemini",
            &[],
            false,
            base_t + 1800,
        );
        assert_eq!(r_fast.notifications.len(), 1);
        assert!(r_fast.notifications[0].title.contains("17%"));
    }

    #[test]
    fn suppresses_non_exhausted_alerts_right_before_window_reset() {
        // 复现 2026-12-13 11:55：距 5h 重置仅剩 5 分钟时跌破 50% 不再发送临期噪音
        let cfg = LamplighterConfig::default();
        let mut gs = store::GroupAlertState::default();
        let base_t = 1_797_134_100;
        let rst = base_t + 314; // 5m 14s 后重置

        evaluate_window_reading(
            &cfg,
            &mut gs,
            &make_win("five-hour", "5h", true, 51.60, Some(rst), Some(true)),
            "Antigravity#P · Gemini",
            &[],
            false,
            base_t - 300,
        );
        let r_imminent = evaluate_window_reading(
            &cfg,
            &mut gs,
            &make_win("five-hour", "5h", true, 42.58, Some(rst), Some(true)),
            "Antigravity#P · Gemini",
            &[],
            false,
            base_t,
        );
        assert!(r_imminent.notifications.is_empty());
        assert_eq!(gs.windows["five-hour"].notified_severity, 1);

        // 若真实耗尽（0%）且距重置 > 2 分钟，仍应立即提醒用户
        let r_exh = evaluate_window_reading(
            &cfg,
            &mut gs,
            &make_win("five-hour", "5h", true, 0.0, Some(rst), Some(true)),
            "Antigravity#P · Gemini",
            &[],
            false,
            base_t + 30,
        );
        assert_eq!(r_exh.notifications.len(), 1);
        assert!(r_exh.notifications[0].title.contains("0%"));
    }

    #[test]
    fn confirms_plan_downgrade_only_after_sustained_polls_and_ignores_missing_plan() {
        let dir = tempfile::tempdir().unwrap();
        let prev = store::set_lamplighter_dir_for_tests(Some(dir.path().to_path_buf()));

        let mut state = store::LamplighterState::default();
        let mut notes = Vec::new();
        let t0 = 1_797_140_000;

        // 初始确立 Ultra
        assert!(!evaluate_account_plan_change(
            &mut state,
            "antigravity",
            "swivox_ag:acc1",
            "Antigravity#U",
            "Ultra",
            true,
            t0,
            &mut notes,
        ));
        assert!(notes.is_empty());

        // 无权威套餐（loadCodeAssist 失败）-> 绝不触发降级
        assert!(!evaluate_account_plan_change(
            &mut state,
            "antigravity",
            "swivox_ag:acc1",
            "Antigravity#U",
            "",
            false,
            t0 + 300,
            &mut notes,
        ));
        assert_eq!(state.plans["swivox_ag:acc1"].plan, "Ultra");

        // 单轮瞬时返回 Free 后又恢复 Ultra -> 绝不误报
        assert!(!evaluate_account_plan_change(
            &mut state,
            "antigravity",
            "swivox_ag:acc1",
            "Antigravity#U",
            "Free",
            true,
            t0 + 600,
            &mut notes,
        ));
        assert!(notes.is_empty());
        assert!(!evaluate_account_plan_change(
            &mut state,
            "antigravity",
            "swivox_ag:acc1",
            "Antigravity#U",
            "Ultra",
            true,
            t0 + 900,
            &mut notes,
        ));
        assert!(notes.is_empty());

        // 连续 3 轮跨度 >= 10 分钟真实降级为 Free -> 确认变更并发送通知
        assert!(!evaluate_account_plan_change(
            &mut state,
            "antigravity",
            "swivox_ag:acc1",
            "Antigravity#U",
            "Free",
            true,
            t0 + 1200,
            &mut notes,
        ));
        assert!(!evaluate_account_plan_change(
            &mut state,
            "antigravity",
            "swivox_ag:acc1",
            "Antigravity#U",
            "Free",
            true,
            t0 + 1500,
            &mut notes,
        ));
        assert!(evaluate_account_plan_change(
            &mut state,
            "antigravity",
            "swivox_ag:acc1",
            "Antigravity#U",
            "Free",
            true,
            t0 + 1800,
            &mut notes,
        ));
        assert_eq!(state.plans["swivox_ag:acc1"].plan, "Free");
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].note.kind, "plan");

        store::set_lamplighter_dir_for_tests(prev);
    }

    #[test]
    fn post_ignition_refresh_never_downgrades_same_cycle_notified_severity() {
        let cfg = LamplighterConfig::default();
        let mut gs = store::GroupAlertState::default();
        let now = 1_797_140_000;
        let rst_5h_old = now - 10;
        let rst_5h_new = now + 18_000;
        let rst_7d = now + 5 * 86_400;

        gs.windows.insert(
            "five-hour".to_string(),
            store::WindowAlertState {
                remaining: 40.0,
                reset: rst_5h_old,
                notified_severity: 1,
                ..Default::default()
            },
        );
        gs.windows.insert(
            "seven-day".to_string(),
            store::WindowAlertState {
                remaining: 49.4,
                reset: rst_7d,
                notified_severity: 1,
                ..Default::default()
            },
        );

        // 点火确认返回：5h 进入新周期（100%），7d 仍是同一周期但副本瞬时抖动成 50.3%（sev=0）
        apply_post_ignition_window_refresh(
            &cfg,
            &mut gs,
            &[
                make_win("five-hour", "5h", true, 100.0, Some(rst_5h_new), Some(true)),
                make_win("seven-day", "7d", false, 50.3, Some(rst_7d), None),
            ],
            now,
        );
        assert_eq!(gs.windows["five-hour"].notified_severity, 0);
        // 7d 同周期绝不能被降级回 0，否则下一轮会重复触发低额提醒
        assert_eq!(gs.windows["seven-day"].notified_severity, 1);
    }

    #[test]
    fn prune_skips_account_removal_when_plugin_sync_failed() {
        let now = 1_800_500_000;
        let mut state = store::LamplighterState::default();
        let gkey = "gemini:swivox_gemini:acc1:gemini:main".to_string();
        state.groups.insert(
            gkey.clone(),
            store::GroupAlertState {
                label: "Gemini#aorz".to_string(),
                last_seen: now - 300,
                ..Default::default()
            },
        );
        state.plans.insert(
            "swivox_gemini:acc1".to_string(),
            store::PlanTrackState {
                plan: "Pro".to_string(),
                checked_at: now - 300,
                ..Default::default()
            },
        );

        prune_stale_client_state(
            &mut state,
            "gemini",
            true,
            false,
            &std::collections::HashSet::new(),
            &BTreeMap::new(),
            now,
        );
        assert!(state.groups.contains_key(&gkey));
        assert!(state.plans.contains_key("swivox_gemini:acc1"));
    }

    #[test]
    fn codex_free_30d_cached_quota_is_not_mislabeled_as_five_hour() {
        let q = crate::official_accounts::OfficialQuota {
            hourly_percentage: 100,
            hourly_reset_time: Some(1_797_586_690),
            hourly_window_minutes: Some(43_200),
            hourly_window_present: Some(true),
            weekly_percentage: 100,
            weekly_reset_time: None,
            weekly_window_minutes: None,
            weekly_window_present: Some(false),
            ..Default::default()
        };
        let wins = windows_from_cached_codex_quota(&q);
        assert_eq!(wins.len(), 1);
        assert_eq!(wins[0].id, "window-720h");
        assert_eq!(wins[0].short_label, "30d");
        assert!(!wins[0].is_five_hour);
    }

    #[test]
    fn reprojects_cached_group_immediately_when_ignition_config_changes() {
        let now = 1_800_000_000;
        let mut group = sample_group("antigravity", "g1", Some(now + 3600), Some(now + 3603));
        group.group_title = "Gemini".to_string();
        let state = store::LamplighterState::default();

        let mut cfg = LamplighterConfig::default();
        cfg.set_antigravity_group_ignite("Gemini", false);
        reproject_cached_group_with_config(&mut group, &cfg, "antigravity", &state, now);
        assert!(!group.ignite_enabled);
        assert_eq!(group.next_ignition_at, None);

        cfg.set_antigravity_group_ignite("Gemini", true);
        reproject_cached_group_with_config(&mut group, &cfg, "antigravity", &state, now);
        assert!(group.ignite_enabled);
        assert!(group.next_ignition_at.is_some());
    }

    #[test]
    fn hydrates_cold_start_windows_from_persisted_state() {
        let mut gs = store::GroupAlertState {
            label: "Gemini#aorzown".to_string(),
            active_windows: Some(vec!["five-hour".to_string(), "seven-day".to_string()]),
            last_seen: 1_797_471_000,
            ..Default::default()
        };
        gs.windows.insert(
            "five-hour".to_string(),
            store::WindowAlertState {
                remaining: 95.0,
                reset: 1_797_474_810,
                ..Default::default()
            },
        );
        gs.windows.insert(
            "seven-day".to_string(),
            store::WindowAlertState {
                remaining: 88.5,
                reset: 1_798_076_010,
                ..Default::default()
            },
        );
        let wins = hydrate_windows_from_persisted_group(&gs);
        assert_eq!(wins.len(), 2);
        assert_eq!(wins[0].id, "five-hour");
        assert!(wins[0].is_five_hour);
        assert_eq!(wins[0].remaining_percent, 95.0);
        assert_eq!(wins[1].id, "seven-day");
        assert!(! wins[1].is_five_hour);
        assert_eq!(wins[1].remaining_percent, 88.5);
    }

    #[test]
    fn plan_weight_is_idempotent_and_clearing_custom_weight_restores_default() {
        let (disp1, w1) = config::plan_display_and_default_weight("codex", Some("pro"));
        assert_eq!(disp1, "Pro $200");
        assert_eq!(w1, 10.0);
        let (disp2, w2) = config::plan_display_and_default_weight("codex", Some(&disp1));
        assert_eq!(disp2, "Pro $200");
        assert_eq!(w2, 10.0);

        let now = 1_800_000_000;
        let mut group = sample_group("codex", "c1", Some(now + 3600), Some(now + 3603));
        group.provider = "codex".to_string();
        group.plan_name = "Pro $200".to_string();
        group.weight = 10.0;

        let state = store::LamplighterState::default();
        let mut cfg = LamplighterConfig::default();
        cfg.account_weights
            .insert(group.account_key.clone(), 42.0);
        reproject_cached_group_with_config(&mut group, &cfg, "codex", &state, now);
        assert_eq!(group.weight, 42.0);
        assert!(group.custom_weight);

        cfg.account_weights.remove(&group.account_key);
        reproject_cached_group_with_config(&mut group, &cfg, "codex", &state, now);
        assert_eq!(group.weight, 10.0);
        assert!(!group.custom_weight);
    }

    #[test]
    fn plan_next_scheduler_wake_honors_poll_intervals_above_300_seconds() {
        let now = 1_800_000_000; // multiple of 600 -> regular_poll = now + 600
        let map: BTreeMap<String, Vec<MonitoredGroupView>> = BTreeMap::new();
        let (sleep_secs, target) = plan_next_scheduler_wake(&map, now, 600);
        assert_eq!(sleep_secs, 600);
        assert!(target.is_none());
    }
}
