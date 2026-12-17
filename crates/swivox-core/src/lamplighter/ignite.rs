//! Lamplighter 5 小时额度窗口自动点火引擎（`07:00..22:30` 排期、滑动占位检测、24h 被拒模型记忆、首包 2 秒流截断与窗口确认）。

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::bail;
use chrono::{Datelike, Local, TimeZone, Utc};
use futures_util::StreamExt;
use serde_json::{Value, json};
use uuid::Uuid;

use super::config::{IgnitionConfig, LamplighterConfig, normalize_client_id};
use super::providers::{
    RawQuotaGroup, UnifiedCredential, build_account_http_client, parse_passive_response_headers,
    query_credential_quotas, summarize_upstream_error_body,
};
use super::store::IgnitionTargetState;

pub const IGNITION_TRIGGER_PROMPT: &str =
    "Reply with only OK. Do not think, do not use tools, do not do anything else.";

type RefusedModelKey = (String, String, String);
type RefusedModelsMap = HashMap<RefusedModelKey, i64>;
type CodexModelsCacheMap = HashMap<String, (i64, Vec<String>)>;

static REFUSED_MODELS: OnceLock<Mutex<RefusedModelsMap>> = OnceLock::new();
static CODEX_MODELS_CACHE: OnceLock<Mutex<CodexModelsCacheMap>> = OnceLock::new();

const CODEX_MODELS_CACHE_TTL_SECS: i64 = 1_800;
const CODEX_MODELS_CLIENT_VERSION: &str = "0.159.0";

fn refused_models_map() -> &'static Mutex<RefusedModelsMap> {
    REFUSED_MODELS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn codex_models_cache() -> &'static Mutex<CodexModelsCacheMap> {
    CODEX_MODELS_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_model_refused(client_id: &str, group_key: &str, model: &str, now: i64) -> bool {
    let Ok(mut map) = refused_models_map().lock() else {
        return false;
    };
    map.retain(|_, exp| *exp > now);
    map.get(&(
        normalize_client_id(client_id).to_string(),
        group_key.to_string(),
        model.to_string(),
    ))
    .is_some_and(|exp| *exp > now)
}

pub(crate) fn mark_model_refused_for_seconds(
    client_id: &str,
    group_key: &str,
    model: &str,
    now: i64,
    ttl_secs: i64,
) {
    if let Ok(mut map) = refused_models_map().lock() {
        map.insert(
            (
                normalize_client_id(client_id).to_string(),
                group_key.to_string(),
                model.to_string(),
            ),
            now + ttl_secs.max(60),
        );
    }
}

pub(crate) fn mark_model_refused_24h(client_id: &str, group_key: &str, model: &str, now: i64) {
    mark_model_refused_for_seconds(client_id, group_key, model, now, 86_400);
}

fn clear_refused_models_for_group(client_id: &str, group_key: &str) {
    let cid = normalize_client_id(client_id);
    if let Ok(mut map) = refused_models_map().lock() {
        map.retain(|(c, g, _), _| !(*c == cid && g == group_key));
    }
}

/// 观测 5h 窗口的最新重置时间与激活态，识别「未启动滑动占位」与 Google `Gemini` 过期后持续 35~40 分钟的幽灵重置占位。
pub fn observe_five_hour_reset(
    ts: &mut IgnitionTargetState,
    reset_at: Option<i64>,
    now: i64,
    passive: bool,
    window_active: Option<bool>,
) {
    let Some(rst) = reset_at.filter(|v| *v > 0) else {
        return;
    };
    if !passive {
        match window_active {
            // 上游明确给出未激活/幽灵占位（exact remainingFraction == 1 且无 description）：立即可点火，不等 40 分钟占位坍缩
            Some(false) => {
                ts.rolling_reset = true;
            }
            // 上游明确给出已激活/已扣减（有 description 或未舍入 remainingFraction < 1.0）：窗口已在真实计时
            Some(true) => {
                ts.rolling_reset = false;
            }
            // 未知激活态（如 Codex 或旧格式兜底）：沿用随钟漂移检测 + 过期后精确 +5h 幽灵跳变兜底
            None => {
                if ts.last_seen_at > 0 && ts.last_reset_seen > 0 {
                    let elapsed = now - ts.last_seen_at;
                    let near_5h = ((rst - now) - 18_000).abs() <= 120;
                    let tol = ((elapsed as f64) * 0.02).clamp(3.0, 10.0) as i64;
                    let drifted_with_clock =
                        elapsed >= 2 && ((rst - ts.last_reset_seen) - elapsed).abs() <= tol;
                    let phantom_jump = ts.last_reset_seen <= now
                        && ((rst - ts.last_reset_seen) - 18_000).abs() <= 5
                        && (ts.last_success_at == 0 || now - ts.last_success_at > 16_200);
                    ts.rolling_reset = (near_5h && drifted_with_clock) || phantom_jump;
                }
            }
        }
    }
    ts.last_reset_seen = rst;
    ts.last_seen_at = now;
    if rst > now && !ts.rolling_reset {
        // 观测到固定的未来重置时间且窗口已真实激活，清空失败退避与熔断
        ts.consecutive_failures = 0;
        ts.retry_at = 0;
        ts.paused_until = 0;
        ts.paused_reason = None;
    }
}

fn local_hour_or_fallback(dt: chrono::DateTime<Local>, hour: u8) -> chrono::DateTime<Local> {
    let h = u32::from(hour.min(23));
    Local
        .with_ymd_and_hms(dt.year(), dt.month(), dt.day(), h, 0, 0)
        .earliest()
        .or_else(|| {
            Local
                .with_ymd_and_hms(dt.year(), dt.month(), dt.day(), (h + 1).min(23), 0, 0)
                .earliest()
        })
        .unwrap_or(dt)
}

pub fn next_morning_start_epoch_for(ig_cfg: &IgnitionConfig, after_epoch: i64) -> i64 {
    let dt = Local
        .timestamp_opt(after_epoch, 0)
        .single()
        .unwrap_or_else(Local::now);
    let today_start = local_hour_or_fallback(dt, ig_cfg.start_hour);
    if dt < today_start {
        today_start.timestamp()
    } else {
        let next_day = dt + chrono::Duration::days(1);
        local_hour_or_fallback(next_day, ig_cfg.start_hour).timestamp()
    }
}

fn day_window_bounds_for(ig_cfg: &IgnitionConfig, epoch: i64) -> (i64, i64) {
    let dt = Local
        .timestamp_opt(epoch, 0)
        .single()
        .unwrap_or_else(Local::now);
    let eff_end_hour = ig_cfg.end_hour.max(ig_cfg.start_hour);
    let start = local_hour_or_fallback(dt, ig_cfg.start_hour);
    let end_base = local_hour_or_fallback(dt, eff_end_hour);
    let end = end_base + chrono::Duration::minutes(i64::from(ig_cfg.end_grace_minutes));
    (start.timestamp(), end.timestamp())
}

fn clamp_to_daily_ignition_window(ig_cfg: &IgnitionConfig, candidate: i64) -> i64 {
    let (day_start, day_end) = day_window_bounds_for(ig_cfg, candidate);
    if candidate < day_start {
        day_start
    } else if candidate <= day_end {
        candidate
    } else {
        next_morning_start_epoch_for(ig_cfg, candidate)
    }
}

/// 按指定客户端独立隔离的点火配置计算额度组下一次计划自动点火时间。
/// 当当前处于夜间休眠时段但 5h 窗口仍在活跃计时且重置时间晚于次日 `start_hour`（如 03:00 观测到 08:00 重置），
/// 直接排期至 `reset + grace`（08:00:03），不再误显示早于窗口重置时间的 `07:00`。
pub fn compute_next_ignition_due_for_client(
    cfg: &LamplighterConfig,
    client_id: &str,
    ts: &IgnitionTargetState,
    current_5h_reset: Option<i64>,
    now: i64,
) -> Option<i64> {
    let ig_cfg = cfg.ignition_for_client(client_id);
    if !ig_cfg.enabled {
        return None;
    }
    if ts.paused_until > now {
        return Some(ts.paused_until);
    }

    let hold = (ts.last_success_at + ig_cfg.post_success_hold_seconds as i64)
        .max(ts.retry_at)
        .max(now);

    let raw_target = if ts.rolling_reset {
        hold
    } else if let Some(rst) = current_5h_reset.filter(|v| *v > now) {
        (rst + ig_cfg.grace_seconds as i64).max(hold)
    } else {
        hold
    };

    Some(clamp_to_daily_ignition_window(ig_cfg, raw_target))
}

fn numeric_segments(name: &str) -> Vec<u64> {
    let mut segs = Vec::new();
    let mut cur = String::new();
    for ch in name.chars() {
        if ch.is_ascii_digit() {
            cur.push(ch);
        } else if !cur.is_empty() {
            if let Ok(v) = cur.parse::<u64>() {
                segs.push(v);
            }
            cur.clear();
        }
    }
    if !cur.is_empty()
        && let Ok(v) = cur.parse::<u64>()
    {
        segs.push(v);
    }
    segs
}

pub fn sort_models_newest_first(models: &mut [String]) {
    models.sort_by(|a, b| {
        let sa = numeric_segments(a);
        let sb = numeric_segments(b);
        sb.cmp(&sa)
            .then_with(|| b.to_ascii_lowercase().cmp(&a.to_ascii_lowercase()))
    });
}

fn is_non_chat_or_disabled_model_id(lower_id: &str) -> bool {
    let trimmed = lower_id.trim();
    trimmed.is_empty()
        || trimmed.ends_with("-disabled")
        || trimmed.ends_with("_disabled")
        || trimmed.contains("-disabled-")
        || trimmed.contains("image")
        || trimmed.contains("imagen")
        || trimmed.contains("banana")
        || trimmed.contains("veo")
        || trimmed.contains("lyria")
        || trimmed.contains("chirp")
        || trimmed.contains("music")
        || trimmed.contains("video")
        || trimmed.contains("genie")
        || trimmed.contains("tab_")
        || trimmed.contains("embedding")
        || trimmed.contains("tts")
        || trimmed.contains("audio")
        || trimmed.contains("whisper")
        || trimmed.contains("realtime")
        || trimmed.contains("moderation")
}

fn has_any_model_token(lower_id: &str, targets: &[&str]) -> bool {
    lower_id
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| targets.contains(&tok))
}

/// 对动态拉取到的 Codex 可用模型列表按轻量低延迟特征排序（不硬编码绑定任何固定版本号）。
pub fn rank_codex_ignition_models(available_model_ids: &[String]) -> Vec<String> {
    let mut buckets: [Vec<String>; 3] = Default::default();
    for raw in available_model_ids {
        let trimmed = raw.trim();
        let l = trimmed.to_ascii_lowercase();
        if is_non_chat_or_disabled_model_id(&l) {
            continue;
        }
        let is_light =
            has_any_model_token(&l, &["mini", "nano", "lite", "flash", "fast", "low"]);
        let is_heavy =
            has_any_model_token(&l, &["pro", "max", "heavy", "high", "xhigh", "thinking"]);
        let tier = if is_light && !is_heavy {
            0
        } else if !is_heavy {
            1
        } else {
            2
        };
        buckets[tier].push(trimmed.to_string());
    }

    let mut ordered = Vec::new();
    for bucket in &mut buckets {
        sort_models_newest_first(bucket);
        for m in bucket.iter() {
            if !ordered.iter().any(|x: &String| x.eq_ignore_ascii_case(m)) {
                ordered.push(m.clone());
            }
        }
    }
    ordered
}

/// 对动态拉取到的 Antigravity 可用模型列表按额度组归属与轻量低延迟特征排序（完全依据实时 `available_model_ids`，不锁死任何固定模型名）。
pub fn rank_antigravity_ignition_models(
    available_model_ids: &[String],
    group_label: &str,
) -> Vec<String> {
    let lower_label = group_label.to_ascii_lowercase();
    let is_argon = lower_label.contains("argon");
    let is_3p = lower_label.contains("claude") || lower_label.contains("gpt");
    let is_gemini = lower_label.contains("gemini") && !is_argon;

    let label_keywords: Vec<String> = lower_label
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| tok.len() >= 3)
        .map(ToString::to_string)
        .collect();

    // 6 档动态优先级：0=极速轻量(flash+low/haiku/mini) -> 1=-low/标准flash -> 2=medium/常规 -> 3=high/opus/pro -> 4=thinking兜底 -> 5=lite末位兜底
    let mut buckets: [Vec<String>; 6] = Default::default();

    let push_into_buckets = |raw_list: &[String], match_all_chat: bool, buckets: &mut [Vec<String>; 6]| {
        for raw in raw_list {
            let trimmed = raw.trim();
            let l = trimmed.to_ascii_lowercase();
            if is_non_chat_or_disabled_model_id(&l) {
                continue;
            }
            if !match_all_chat {
                let matched = if is_argon {
                    l.contains("argon")
                } else if is_3p {
                    l.contains("claude") || l.contains("gpt") || !l.contains("gemini")
                } else if is_gemini || lower_label.is_empty() {
                    l.contains("gemini") && !l.contains("argon")
                } else {
                    label_keywords.iter().any(|kw| l.contains(kw))
                };
                if !matched {
                    continue;
                }
            }

            let is_lite = has_any_model_token(&l, &["lite"]);
            let is_thinking = has_any_model_token(&l, &["thinking"]);
            let is_low = has_any_model_token(&l, &["low"]);
            let is_medium = has_any_model_token(&l, &["medium"]);
            let is_heavy = has_any_model_token(&l, &["high", "xhigh", "opus", "pro"]);
            let is_ultra_light = (has_any_model_token(&l, &["flash"]) && is_low)
                || has_any_model_token(&l, &["haiku", "mini", "nano", "fast"]);

            let tier = if is_lite {
                // `lite` 模型在常规 5h 配额桶中通常不计费，仅在账号没有任何其它可用模型时作末位兜底
                5
            } else if is_thinking {
                4
            } else if is_ultra_light {
                0
            } else if is_low
                || (l.contains("flash") && !l.contains("tiered") && !is_medium && !is_heavy)
            {
                1
            } else if !is_heavy {
                2
            } else {
                3
            };
            buckets[tier].push(trimmed.to_string());
        }
    };

    push_into_buckets(available_model_ids, false, &mut buckets);
    if buckets.iter().all(Vec::is_empty) {
        // 若上游未来新增全新命名的额度组，自动回退使用该账号全部可用对话模型动态排序
        push_into_buckets(available_model_ids, true, &mut buckets);
    }

    // 若已存在非 lite 的计费可用模型，则不把不计入 5h 桶的 lite 模型混入候选队列
    let has_non_lite = buckets[..5].iter().any(|b| !b.is_empty());
    let active_slice_len = if has_non_lite { 5 } else { 6 };

    let mut ordered = Vec::new();
    for bucket in &mut buckets[..active_slice_len] {
        sort_models_newest_first(bucket);
        for m in bucket.iter() {
            if !ordered.iter().any(|x: &String| x.eq_ignore_ascii_case(m)) {
                ordered.push(m.clone());
            }
        }
    }
    ordered
}

/// 动态拉取当前 Codex 官方账号实时可用的模型列表（带 30 分钟账号级内存缓存，严守客户端代理隔离）。
async fn discover_codex_available_models(cred: &mut UnifiedCredential) -> Vec<String> {
    let now = Utc::now().timestamp();
    if let Ok(cache) = codex_models_cache().lock()
        && let Some((ts, cached)) = cache.get(&cred.account_key)
        && now - *ts < CODEX_MODELS_CACHE_TTL_SECS
        && !cached.is_empty()
    {
        return cached.clone();
    }

    let ua = format!(
        "codex-tui/{CODEX_MODELS_CLIENT_VERSION} (Swivox-Lamplighter)"
    );
    if let Ok(client) = build_account_http_client(cred, 12, &ua) {
        let base = crate::official_login::official_base_url();
        let endpoint = format!("{}/models", base.trim().trim_end_matches('/'));
        for attempt in 0..2 {
            let mut req = client
                .get(&endpoint)
                .query(&[("client_version", CODEX_MODELS_CLIENT_VERSION)])
                .bearer_auth(cred.access_token.trim())
                .header("originator", "codex_cli_rs")
                .header("version", CODEX_MODELS_CLIENT_VERSION);
            if let Some(ref aid) = cred.chatgpt_account_id
                && !aid.trim().is_empty()
            {
                req = req.header("Chatgpt-Account-Id", aid.trim());
            }
            let Ok(resp) = req.send().await else {
                break;
            };
            if resp.status().as_u16() == 401 && attempt == 0 && force_refresh_credential_on_401(cred).await {
                continue;
            }
            if resp.status().is_success()
                && let Ok(text) = resp.text().await
                && let Ok(val) = serde_json::from_str::<Value>(&text)
            {
                let models = crate::model_catalog::parse_official_model_ids(&val);
                if !models.is_empty() {
                    if let Ok(mut cache) = codex_models_cache().lock() {
                        cache.insert(cred.account_key.clone(), (now, models.clone()));
                    }
                    return models;
                }
            }
            break;
        }
    }

    // 网络抖动时尝试从本机 Codex 已缓存的 model_catalog_json 动态读取可见模型，仍不锁死任何固定模型名
    let codex_home = crate::codex_home::default_codex_home_dir();
    if let Ok(cfg_raw) = std::fs::read_to_string(codex_home.join("config.toml"))
        && let Ok(doc) = cfg_raw.parse::<toml::Value>()
        && let Some(cat_path) = doc.get("model_catalog_json").and_then(toml::Value::as_str)
    {
        let resolved = if std::path::Path::new(cat_path).is_absolute() {
            std::path::PathBuf::from(cat_path)
        } else {
            codex_home.join(cat_path)
        };
        if let Ok(cat_raw) = std::fs::read_to_string(resolved)
            && let Ok(cat_val) = serde_json::from_str::<Value>(&cat_raw)
        {
            let models = crate::model_catalog::parse_official_model_ids(&cat_val);
            if !models.is_empty() {
                return models;
            }
        }
    }

    Vec::new()
}

/// 动态获取当前 Google Cloud Code（Antigravity）账号实时可用的模型列表（若本地快照尚未缓存则即时请求 `fetchAvailableModels`）。
async fn discover_antigravity_available_models(cred: &mut UnifiedCredential) -> Vec<String> {
    if cred.source_kind == "swivox_ag" {
        let ag_state = crate::antigravity::load_antigravity_state();
        if let Some(acc) = ag_state.accounts.iter().find(|a| a.id == cred.raw_account_id)
            && let Some(ref q) = acc.quota
            && !q.available_model_ids.is_empty()
        {
            let filtered: Vec<String> = q
                .available_model_ids
                .iter()
                .filter(|m| !is_non_chat_or_disabled_model_id(&m.to_ascii_lowercase()))
                .cloned()
                .collect();
            if !filtered.is_empty() {
                return filtered;
            }
        }
        if let Ok(snap) = crate::antigravity::refresh_account_quota(&cred.raw_account_id).await {
            if let Some(pid) = snap.project_id.filter(|s| !s.trim().is_empty()) {
                cred.google_project_id = Some(pid);
            }
            return snap.available_model_ids;
        }
    } else {
        let effective_proxy = super::providers::resolve_effective_ignition_proxy_spec(cred);
        if let Ok(snap) = crate::antigravity::fetch_antigravity_quota(
            &cred.access_token,
            cred.google_project_id.as_deref(),
            effective_proxy.as_deref(),
        )
        .await
        {
            if let Some(pid) = snap.project_id.filter(|s| !s.trim().is_empty()) {
                cred.google_project_id = Some(pid);
            }
            return snap.available_model_ids;
        }
    }
    Vec::new()
}

async fn resolve_ignition_candidates(
    cfg: &LamplighterConfig,
    cred: &mut UnifiedCredential,
    group_key: &str,
    group_label: &str,
    last_verified_model: Option<&str>,
) -> Vec<String> {
    let now = Utc::now().timestamp();
    let live_ranked = match cred.provider.as_str() {
        "antigravity" => {
            let available = discover_antigravity_available_models(cred).await;
            rank_antigravity_ignition_models(&available, group_label)
        }
        "codex" => {
            let available = discover_codex_available_models(cred).await;
            rank_codex_ignition_models(&available)
        }
        _ => Vec::new(),
    };

    let mut ordered: Vec<String> = Vec::new();
    let push_unique = |list: &mut Vec<String>, m: &str| {
        let t = m.trim();
        if !t.is_empty() && !list.iter().any(|x| x.eq_ignore_ascii_case(t)) {
            list.push(t.to_string());
        }
    };

    // 1. 若配置中存在可选偏好模型，仅作为首选提示排在最前，绝不锁死（失败时自动回退后续动态可用模型）
    let rule = cfg.provider_rule(&cred.provider);
    if let Some(group_pref) = rule.models.get(group_label).filter(|s| !s.trim().is_empty()) {
        push_unique(&mut ordered, group_pref);
    } else if !rule.model.trim().is_empty() {
        push_unique(&mut ordered, &rule.model);
    }

    // 2. 若上一轮已验证能真实推动该额度组 5h 窗口的模型仍在当前实时可用列表中，优先复用以减少探测轮次
    if let Some(last_ok) = last_verified_model.map(str::trim).filter(|s| !s.is_empty())
        && live_ranked.iter().any(|m| m.eq_ignore_ascii_case(last_ok))
    {
        push_unique(&mut ordered, last_ok);
    }

    // 3. 追加当前账号全部动态可用候选模型（按轻量/低延迟与新代次动态排序）
    for m in &live_ranked {
        push_unique(&mut ordered, m);
    }

    let mut filtered: Vec<String> = ordered
        .iter()
        .filter(|m| !is_model_refused(&cred.client_id, group_key, m, now))
        .cloned()
        .collect();

    // 若此前临时拉黑导致候选被全部滤空，自动清空该组临时拉黑记录并重新开放全部实时可用模型
    if filtered.is_empty() && !ordered.is_empty() {
        clear_refused_models_for_group(&cred.client_id, group_key);
        filtered = ordered;
    }

    filtered.truncate(8);
    filtered
}

#[derive(Debug, Clone)]
pub struct IgnitionExecutionResult {
    pub model_used: String,
    pub confirmed_reset_at: i64,
    pub refreshed_groups: Vec<RawQuotaGroup>,
}

async fn ensure_credential_fresh_before_ignition(cred: &mut UnifiedCredential) -> anyhow::Result<()> {
    match cred.source_kind.as_str() {
        "swivox_ag" => {
            let acc = crate::antigravity::ensure_fresh_account_token(&cred.raw_account_id).await?;
            cred.access_token = acc.token.access_token;
            cred.refresh_token = Some(acc.token.refresh_token);
            if let Some(pid) = acc
                .token
                .project_id
                .or_else(|| acc.quota.and_then(|q| q.project_id))
                .filter(|s| !s.trim().is_empty())
            {
                cred.google_project_id = Some(pid);
            }
            if cred
                .google_project_id
                .as_deref()
                .map(str::trim)
                .unwrap_or("")
                .is_empty()
                && let Ok(snap) = crate::antigravity::refresh_account_quota(&cred.raw_account_id).await
                && let Some(pid) = snap.project_id.filter(|s| !s.trim().is_empty())
            {
                cred.google_project_id = Some(pid);
            }
        }
        "swivox_codex"
            if crate::official_accounts::is_access_token_expired_or_near_expiry(&cred.access_token)
                && crate::official_accounts::refresh_official_account_quota(&cred.raw_account_id)
                    .await
                    .is_ok()
            => {
                let reloaded = crate::official_accounts::load_official_accounts_state();
                if let Some(updated) = reloaded
                    .accounts
                    .into_iter()
                    .find(|a| a.id == cred.raw_account_id)
                {
                    cred.access_token = updated.tokens.access_token;
                    cred.refresh_token = updated.tokens.refresh_token;
                }
            }
        _ => {}
    }
    Ok(())
}

async fn force_refresh_credential_on_401(cred: &mut UnifiedCredential) -> bool {
    match cred.source_kind.as_str() {
        "swivox_ag" => {
            if let Ok(acc) =
                crate::antigravity::force_refresh_account_token(&cred.raw_account_id).await
            {
                cred.access_token = acc.token.access_token;
                cred.refresh_token = Some(acc.token.refresh_token);
                if acc.token.project_id.is_some() {
                    cred.google_project_id = acc.token.project_id;
                }
                return true;
            }
            false
        }
        "swivox_codex" => {
            if crate::official_accounts::refresh_official_account_quota(&cred.raw_account_id)
                .await
                .is_ok()
            {
                let reloaded = crate::official_accounts::load_official_accounts_state();
                if let Some(updated) = reloaded
                    .accounts
                    .into_iter()
                    .find(|a| a.id == cred.raw_account_id)
                {
                    cred.access_token = updated.tokens.access_token;
                    cred.refresh_token = updated.tokens.refresh_token;
                    return true;
                }
            }
            false
        }
        "swivox_gemini" => false,
        _ => {
            let effective_proxy = super::providers::resolve_effective_ignition_proxy_spec(cred);
            if super::config::is_google_cloudcode_provider(&cred.provider)
                && let Some(ref rt) = cred.refresh_token.clone()
                && !rt.trim().is_empty()
                && let Ok(refreshed) = crate::antigravity::refresh_google_access_token(
                    rt,
                    None,
                    effective_proxy.as_deref(),
                )
                .await
            {
                cred.access_token = refreshed.access_token;
                cred.refresh_token = Some(refreshed.refresh_token);
                return true;
            }
            false
        }
    }
}

/// 对指定账号与额度组执行一次真实最小流式点火（命中首个活跃生成事件即刻截断流，随后快速轮询确认新 5h 重置时间）。
fn is_account_wide_fatal_ignition_error(status_code: Option<u16>, msg: &str) -> bool {
    if status_code == Some(401) {
        return true;
    }
    let lower = msg.to_ascii_lowercase();
    [
        "invalid_grant",
        "account_deactivated",
        "token_revoked",
        "validation_required",
        "verify your account",
        "further action is required",
    ]
    .iter()
    .any(|pat| lower.contains(pat))
}

/// 对指定账号与额度组执行一次真实最小流式点火（动态拉取并遍历当前账号可用模型列表，单模型不可用/限流/未计费时自动切换下一可用模型）。
pub async fn execute_ignition_once(
    cfg: &LamplighterConfig,
    cred: &mut UnifiedCredential,
    group_key: &str,
    group_label: &str,
    last_verified_model: Option<&str>,
) -> anyhow::Result<IgnitionExecutionResult> {
    if !super::config::provider_supports_ignition(&cred.provider) {
        bail!("当前服务不支持无状态后台自动点火");
    }
    if let Some(ref pid) = cred.plugin_id
        && pid != "codex"
        && cred.source_kind != "swivox_ag"
    {
        let effective_proxy = super::providers::resolve_effective_ignition_proxy_spec(cred);
        let res = crate::plugin_runner::execute_plugin_lamplighter_ignition(
            pid,
            &cred.raw_account_id,
            group_key,
            group_label,
            last_verified_model,
            effective_proxy.as_deref(),
        )
        .await?;
        return Ok(IgnitionExecutionResult {
            model_used: res.model_used,
            confirmed_reset_at: res.confirmed_reset_at,
            refreshed_groups: super::providers::standard_groups_to_raw(res.refreshed_groups),
        });
    }
    ensure_credential_fresh_before_ignition(cred).await?;

    let candidates =
        resolve_ignition_candidates(cfg, cred, group_key, group_label, last_verified_model).await;
    if candidates.is_empty() {
        bail!("未能从上游获取到当前账号可用的点火候选模型，请稍后刷新配额重试。");
    }

    let start_ts = Utc::now().timestamp();
    let mut last_send_err = None;
    let max_attempts = candidates.len().min(6);

    for (idx, model) in candidates.iter().take(max_attempts).enumerate() {
        let passive_groups = match send_minimal_streaming_prompt(cred, model).await {
            Ok(passive) => passive,
            Err((status_code, msg)) => {
                if is_account_wide_fatal_ignition_error(status_code, &msg) {
                    bail!("{msg}");
                }
                // 单模型不可用/无权限（400/403/404/422）冷却 24h，单模型容量繁忙/上游抖动（429/5xx/网络超时）冷却 15m，立即自动切换下一可用模型
                let ttl = if matches!(status_code, Some(400) | Some(403) | Some(404) | Some(422)) {
                    86_400
                } else {
                    900
                };
                mark_model_refused_for_seconds(&cred.client_id, group_key, model, start_ts, ttl);
                last_send_err = Some(msg);
                if idx + 1 < max_attempts {
                    continue;
                }
                break;
            }
        };

        // Codex 若在响应头已返回已计时的 5h 窗口，可直接零等待确认
        let check_now = Utc::now().timestamp();
        if cred.provider == "codex"
            && let Some(groups) = passive_groups
            && let Some(rst) = groups
                .iter()
                .flat_map(|g| g.windows.iter())
                .find(|w| w.is_five_hour && w.remaining_percent < 100.0)
                .and_then(|w| w.reset_at.filter(|r| *r > check_now))
        {
            return Ok(IgnitionExecutionResult {
                model_used: model.clone(),
                confirmed_reset_at: rst,
                refreshed_groups: groups,
            });
        }

        // 快速渐进轮询确认该组 5h 窗口真正启动了固定倒计时（规避未计费模型留下的 `now + 18005s` 浮动占位与幽灵重置占位）
        let is_cloudcode = super::config::is_google_cloudcode_provider(&cred.provider);
        let mut baseline_suspect_rst: Option<i64> = None;
        let mut drifted_placeholder = false;
        let mut seen_inactive_count: u32 = 0;

        for wait_ms in [350u64, 1200, 2200, 3000] {
            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            let Ok(groups) = query_credential_quotas(cred, cfg.request_timeout_seconds).await else {
                continue;
            };
            let now = Utc::now().timestamp();
            let win5 = groups
                .iter()
                .filter(|grp| !is_cloudcode || grp.source_label == group_label)
                .flat_map(|grp| grp.windows.iter())
                .find(|w| w.is_five_hour);
            let Some(w) = win5 else {
                continue;
            };
            let Some(rst) = w.reset_at.filter(|r| *r > now) else {
                continue;
            };

            // Cloud Code 上游明确给出 5h 激活态时优先使用精确信号：
            // Some(true) 立即 350ms 确认；Some(false) 绝不误判为已激活，等待落账若仍未激活则切下一模型
            if is_cloudcode {
                if w.window_active == Some(true) {
                    return Ok(IgnitionExecutionResult {
                        model_used: model.clone(),
                        confirmed_reset_at: rst,
                        refreshed_groups: groups,
                    });
                }
                if w.window_active == Some(false) {
                    seen_inactive_count += 1;
                    if seen_inactive_count >= 3 {
                        drifted_placeholder = true;
                        break;
                    }
                    continue;
                }
            }

            // 剩余额度已小于 100% 或剩余秒数显著小于 5h 浮动占位（< 17985s），说明窗口已真实计时
            if !is_cloudcode || w.remaining_percent < 99.99 || rst - now < 17_985 {
                return Ok(IgnitionExecutionResult {
                    model_used: model.clone(),
                    confirmed_reset_at: rst,
                    refreshed_groups: groups,
                });
            }

            // 处于 100% 且 `rst ≈ now + 18000s` 时，通过两次间隔 >= 2s 的采样区分「刚启动的固定重置点」与「随时间漂移的未启动占位」
            match baseline_suspect_rst {
                None => {
                    baseline_suspect_rst = Some(rst);
                    tokio::time::sleep(Duration::from_millis(2100)).await;
                    if let Ok(recheck_groups) =
                        query_credential_quotas(cred, cfg.request_timeout_seconds).await
                    {
                        let recheck_now = Utc::now().timestamp();
                        if let Some(w2) = recheck_groups
                            .iter()
                            .filter(|grp| !is_cloudcode || grp.source_label == group_label)
                            .flat_map(|grp| grp.windows.iter())
                            .find(|w| w.is_five_hour)
                            && let Some(rst2) = w2.reset_at.filter(|r| *r > recheck_now)
                        {
                            if w2.window_active == Some(true)
                                || (w2.window_active.is_none()
                                    && (w2.remaining_percent < 99.99 || (rst2 - rst).abs() <= 1))
                            {
                                return Ok(IgnitionExecutionResult {
                                    model_used: model.clone(),
                                    confirmed_reset_at: rst2,
                                    refreshed_groups: recheck_groups,
                                });
                            }
                            drifted_placeholder = true;
                            break;
                        }
                    }
                }
                Some(prev_rst) => {
                    if (rst - prev_rst).abs() <= 1 {
                        return Ok(IgnitionExecutionResult {
                            model_used: model.clone(),
                            confirmed_reset_at: rst,
                            refreshed_groups: groups,
                        });
                    }
                    drifted_placeholder = true;
                    break;
                }
            }
        }

        if drifted_placeholder {
            mark_model_refused_24h(&cred.client_id, group_key, model, start_ts);
            last_send_err = Some(format!(
                "模型 {model} 未计入「{group_label}」5 小时配额桶（窗口仍处于未激活/浮动占位状态）"
            ));
            if idx + 1 < max_attempts {
                continue;
            }
        } else {
            last_send_err = Some(format!(
                "点火请求已发出（{model}），但尚未确认到新的 5 小时窗口重置时间。"
            ));
            break;
        }
    }

    bail!(
        "{}",
        last_send_err.unwrap_or_else(|| "点火模型均未能启动新的 5 小时窗口".to_string())
    )
}

async fn send_minimal_streaming_prompt(
    cred: &mut UnifiedCredential,
    model: &str,
) -> Result<Option<Vec<RawQuotaGroup>>, (Option<u16>, String)> {
    let mut resp_opt = None;
    for attempt in 0..2 {
        let resp = match cred.provider.as_str() {
            "codex" => {
                let ua = "codex-tui/0.154.0 (Mac OS 26.5.2; arm64) Swivox-Lamplighter";
                let client = build_account_http_client(cred, 20, ua)
                    .map_err(|e| (None, e.to_string()))?;
                let mut req = client
                    .post("https://chatgpt.com/backend-api/codex/responses")
                    .bearer_auth(cred.access_token.trim())
                    .header("Content-Type", "application/json")
                    .header("Accept", "text/event-stream")
                    .json(&json!({
                        "model": model,
                        "instructions": "Reply with only OK.",
                        "input": [{
                            "role": "user",
                            "content": [{ "type": "input_text", "text": IGNITION_TRIGGER_PROMPT }]
                        }],
                        "tools": [],
                        "stream": true,
                        "store": false
                    }));
                if let Some(ref aid) = cred.chatgpt_account_id
                    && !aid.trim().is_empty()
                {
                    req = req.header("Chatgpt-Account-Id", aid.trim());
                }
                req.send().await.map_err(|e| (None, e.to_string()))?
            }
            "antigravity" | "gemini" => {
                let client = build_account_http_client(
                    cred,
                    20,
                    crate::antigravity::ANTIGRAVITY_HUB_USER_AGENT,
                )
                .map_err(|e| (None, e.to_string()))?;
                let body = json!({
                    "project": cred.google_project_id.clone().unwrap_or_default(),
                    "requestId": format!("agent-{}", Uuid::new_v4()),
                    "model": model,
                    "userAgent": "antigravity",
                    "request": {
                        "contents": [{
                            "role": "user",
                            "parts": [{ "text": IGNITION_TRIGGER_PROMPT }]
                        }],
                        "generationConfig": { "temperature": 0.0 }
                    }
                });
                // 严格锁定 daily-cloudcode-pa，与配额查询同源，瞬时 5xx/网络错误做单次短退避重试而不跨环境回退
                const ANTIGRAVITY_STREAM_ENDPOINT: &str =
                    "https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse";
                let mut last_net_err = None;
                let mut got_resp = None;
                for net_attempt in 0..2 {
                    match client
                        .post(ANTIGRAVITY_STREAM_ENDPOINT)
                        .bearer_auth(cred.access_token.trim())
                        .header("Content-Type", "application/json")
                        .json(&body)
                        .send()
                        .await
                    {
                        Ok(r) => {
                            if r.status().is_server_error() && net_attempt == 0 {
                                tokio::time::sleep(Duration::from_millis(450)).await;
                                continue;
                            }
                            got_resp = Some(r);
                            break;
                        }
                        Err(e) => {
                            last_net_err = Some(e.to_string());
                            if net_attempt == 0 {
                                tokio::time::sleep(Duration::from_millis(450)).await;
                            }
                        }
                    }
                }
                match got_resp {
                    Some(r) => r,
                    None => {
                        return Err((
                            None,
                            last_net_err.unwrap_or_else(|| "请求 Cloud Code 流式接口失败".to_string()),
                        ));
                    }
                }
            }
            other => {
                return Err((None, format!("该服务不支持自动点火: {other}")));
            }
        };

        if resp.status().as_u16() == 401
            && attempt == 0
            && force_refresh_credential_on_401(cred).await
        {
            continue;
        }
        resp_opt = Some(resp);
        break;
    }

    let resp = resp_opt.ok_or_else(|| (None, "点火请求未能完成发送".to_string()))?;
    let status = resp.status();
    if !status.is_success() {
        let code = status.as_u16();
        let err_text = resp.text().await.unwrap_or_default();
        return Err((
            Some(code),
            format!("HTTP {code}: {}", summarize_upstream_error_body(&err_text, 220)),
        ));
    }

    let passive_groups = if cred.provider == "codex" {
        let hdrs: BTreeMap<String, String> = resp
            .headers()
            .iter()
            .filter_map(|(k, v)| {
                Some((k.as_str().to_ascii_lowercase(), v.to_str().ok()?.to_string()))
            })
            .collect();
        parse_passive_response_headers(&hdrs, Utc::now().timestamp()).map(|(_, wins)| {
            vec![RawQuotaGroup {
                raw_group_key: "codex:main".to_string(),
                source_label: "GPT".to_string(),
                windows: wins,
                detected_plan: None,
            }]
        })
    } else {
        None
    };

    // 按跨包行缓冲监听 SSE：命中首个有效生成/结束帧立即关闭连接，不再硬等 2 秒
    let mut stream = resp.bytes_stream();
    let hard_deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut line_buf = String::new();

    while let Ok(Some(Ok(chunk))) = tokio::time::timeout_at(hard_deadline, stream.next()).await {
        line_buf.push_str(&String::from_utf8_lossy(&chunk));
        let mut should_stop = false;
        while let Some(pos) = line_buf.find('\n') {
            let line = line_buf[..pos].trim();
            if let Some(data) = line.strip_prefix("data:").map(str::trim)
                && sse_data_indicates_stream_active(data)
            {
                should_stop = true;
                break;
            }
            line_buf.drain(..=pos);
        }
        if should_stop {
            break;
        }
    }

    Ok(passive_groups)
}

/// 判定单个 SSE `data:` 负载是否已表明上游开始生成或完成响应（覆盖 OpenAI / Anthropic / Google Cloud Code 格式）。
pub fn sse_data_indicates_stream_active(data: &str) -> bool {
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed == "[DONE]" {
        return true;
    }
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return false;
    };
    if val
        .get("delta")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
        || val
            .pointer("/delta/text")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
    {
        return true;
    }
    if val
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|t| {
            matches!(
                t,
                "response.output_text.delta"
                    | "response.output_text.done"
                    | "response.completed"
                    | "content_block_delta"
                    | "message_delta"
                    | "message_stop"
            )
        })
    {
        return true;
    }
    let has_parts = ["/response/candidates/0/content/parts", "/candidates/0/content/parts"]
        .iter()
        .any(|ptr| {
            val.pointer(ptr)
                .and_then(Value::as_array)
                .is_some_and(|arr| !arr.is_empty())
        });
    if has_parts {
        return true;
    }
    val.pointer("/response/candidates/0/finishReason").is_some()
        || val.pointer("/candidates/0/finishReason").is_some()
        || val.pointer("/response/usageMetadata").is_some()
        || val.get("usageMetadata").is_some()
}

/// 记录指定客户端的自动点火失败并应用 `5m -> 15m -> 次日 07:00` 熔断保护规则（返回是否需要发送熔断告警）。
pub fn record_auto_ignition_failure_for_client(
    cfg: &LamplighterConfig,
    client_id: &str,
    ts: &mut IgnitionTargetState,
    err_msg: &str,
    now: i64,
) -> Option<(String, i64)> {
    let ig_cfg = cfg.ignition_for_client(client_id);
    let lower = err_msg.to_ascii_lowercase();
    // 仅对不可自动恢复的永久权限/凭据吊销错误立即熔断至次日；偶发 401/429/窗口延迟走 5m -> 15m -> 次日阶梯退避
    let is_permanent_hard = [
        "http 403",
        "invalid_grant",
        "account_deactivated",
        "token_revoked",
    ]
    .iter()
    .any(|pat| lower.contains(pat));

    ts.consecutive_failures = ts.consecutive_failures.saturating_add(1);
    let collapsed = err_msg.split_whitespace().collect::<Vec<_>>().join(" ");
    let summary: String = collapsed.chars().take(180).collect();

    if is_permanent_hard || ts.consecutive_failures >= ig_cfg.max_transient_failures {
        let pause_to = next_morning_start_epoch_for(ig_cfg, now);
        ts.paused_until = pause_to;
        ts.paused_reason = Some(summary.clone());
        ts.retry_at = 0;
        if ts.circuit_notified_for != pause_to {
            ts.circuit_notified_for = pause_to;
            return Some((summary, pause_to));
        }
        return None;
    }

    let mult = ig_cfg
        .failure_backoff_multiplier
        .saturating_pow(ts.consecutive_failures.saturating_sub(1));
    let delay = ig_cfg.failure_retry_seconds.saturating_mul(u64::from(mult));
    ts.retry_at = now + delay as i64;
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_multiline_google_json_401_without_truncating_at_brace() {
        let raw = "{\n  \"error\": {\n    \"code\": 401,\n    \"message\": \"Request had invalid authentication credentials.\"\n  }\n}";
        let summary = summarize_upstream_error_body(raw, 200);
        assert_eq!(summary, "Request had invalid authentication credentials.");
    }

    #[test]
    fn transient_401_uses_step_backoff_before_morning_circuit_break() {
        let cfg = LamplighterConfig::default();
        let mut ts = IgnitionTargetState::default();
        let now = 1_795_396_500;

        // 第 1 次偶发 401：退避重试而非直接暂停至次日
        let first = record_auto_ignition_failure_for_client(
            &cfg,
            "antigravity",
            &mut ts,
            "HTTP 401: Request had invalid authentication credentials.",
            now,
        );
        assert!(first.is_none());
        assert_eq!(ts.paused_until, 0);
        assert!(ts.retry_at > now);

        // 永久 403 / invalid_grant：立即熔断保护
        let hard = record_auto_ignition_failure_for_client(
            &cfg,
            "antigravity",
            &mut ts,
            "HTTP 403: Permission denied",
            now + 60,
        );
        assert!(hard.is_some());
        assert!(ts.paused_until > now + 60);
    }

    #[test]
    fn ranks_dynamic_available_models_by_capability_traits_without_hardcoded_locks() {
        let models = vec![
            "claude-opus-5-5-disabled".to_string(),
            "claude-opus-5-5-high".to_string(),
            "claude-sonnet-5-5-high".to_string(),
            "claude-sonnet-5-5-low".to_string(),
            "claude-sonnet-5-5-medium".to_string(),
            "gemini-2.5-flash".to_string(),
            "gemini-3-flash".to_string(),
            "gemini-3.5-flash-lite".to_string(),
            "gemini-3.8-flash-high".to_string(),
            "gemini-3.8-flash-low".to_string(),
            "gemini-3.8-flash-tiered".to_string(),
            "gemini-nano-banana-3".to_string(),
            "gemini-4-argon-high".to_string(),
            "gemini-4-argon-low".to_string(),
            "gemini-4-argon-medium".to_string(),
            "gemini-4-carbon-disabled".to_string(),
            "gemini-4-hydrogen-low".to_string(),
            "gpt-oss-120b-medium".to_string(),
            "tab_flash_lite_preview".to_string(),
        ];

        let gemini_ranked = rank_antigravity_ignition_models(&models, "Gemini");
        assert!(!gemini_ranked.contains(&"gemini-4-carbon-disabled".to_string()));
        assert!(!gemini_ranked.contains(&"gemini-3.5-flash-lite".to_string()));
        assert!(!gemini_ranked.contains(&"gemini-nano-banana-3".to_string()));
        assert!(!gemini_ranked.contains(&"tab_flash_lite_preview".to_string()));
        assert_eq!(
            gemini_ranked.first().map(String::as_str),
            Some("gemini-3.8-flash-low")
        );
        let flash_low_pos = gemini_ranked
            .iter()
            .position(|m| m == "gemini-3.8-flash-low")
            .unwrap();
        let h2_low_pos = gemini_ranked
            .iter()
            .position(|m| m == "gemini-4-hydrogen-low")
            .unwrap();
        let tiered_pos = gemini_ranked
            .iter()
            .position(|m| m == "gemini-3.8-flash-tiered")
            .unwrap();
        assert!(flash_low_pos < h2_low_pos && h2_low_pos < tiered_pos);

        // 若未来上游仅剩全新未知代次的模型，无需发版即可动态适配
        let future_only = vec![
            "gemini-7-quantum-high".to_string(),
            "gemini-7-quantum-low".to_string(),
            "claude-nebula-9-low".to_string(),
        ];
        let future_gemini = rank_antigravity_ignition_models(&future_only, "Gemini");
        assert_eq!(
            future_gemini,
            vec!["gemini-7-quantum-low", "gemini-7-quantum-high"]
        );
        let future_cp = rank_antigravity_ignition_models(&future_only, "Claude / GPT");
        assert_eq!(future_cp, vec!["claude-nebula-9-low"]);

        let codex_live = vec![
            "gpt-6.2-pro".to_string(),
            "gpt-6.2-codex".to_string(),
            "gpt-6.2-codex-mini".to_string(),
            "gpt-image-2.6".to_string(),
        ];
        let codex_ranked = rank_codex_ignition_models(&codex_live);
        assert_eq!(
            codex_ranked,
            vec!["gpt-6.2-codex-mini", "gpt-6.2-codex", "gpt-6.2-pro"]
        );
    }

    #[test]
    fn sse_stream_activity_detector_handles_openai_anthropic_and_cloudcode_chunks() {
        assert!(!sse_data_indicates_stream_active(""));
        assert!(sse_data_indicates_stream_active("[DONE]"));
        assert!(sse_data_indicates_stream_active(r#"{"delta":"OK"}"#));
        assert!(sse_data_indicates_stream_active(
            r#"{"type":"content_block_delta","delta":{"text":"OK"}}"#
        ));
        assert!(sse_data_indicates_stream_active(
            r#"{"response":{"candidates":[{"content":{"parts":[{"thought":true,"text":""}]}}]}}"#
        ));
        assert!(sse_data_indicates_stream_active(
            r#"{"response":{"candidates":[{"finishReason":"STOP"}]}}"#
        ));
    }

    #[test]
    fn phantom_five_hour_reset_immediately_triggers_ignition_without_40m_drift() {
        let mut cfg = LamplighterConfig::default();
        cfg.ignition_for_client_mut("antigravity").start_hour = 0;
        cfg.ignition_for_client_mut("antigravity").end_hour = 23;
        cfg.ignition_for_client_mut("antigravity").end_grace_minutes = 59;

        // 模拟中午 12:00:00 窗口已过期，12:00:03 上游返回幽灵占位 `old_reset + 18000` 且 `window_active = Some(false)`
        let old_reset = 1_796_529_600; // 2026-12-06 12:00:00 UTC+8 (approx)
        let now = old_reset + 3;
        let phantom_reset = old_reset + 18_000;

        let mut ts = IgnitionTargetState {
            last_reset_seen: old_reset,
            last_seen_at: old_reset - 300,
            last_success_at: old_reset - 18_000,
            ..Default::default()
        };

        observe_five_hour_reset(&mut ts, Some(phantom_reset), now, false, Some(false));
        assert!(ts.rolling_reset);
        let due = compute_next_ignition_due_for_client(
            &cfg,
            "antigravity",
            &ts,
            Some(phantom_reset),
            now,
        );
        assert_eq!(due, Some(now));

        // 同样在无 window_active 字段兜底路径下，精确 +18000s 跳变也应识别为幽灵占位
        let mut ts_fallback = IgnitionTargetState {
            last_reset_seen: old_reset,
            last_seen_at: old_reset - 300,
            last_success_at: old_reset - 18_000,
            ..Default::default()
        };
        observe_five_hour_reset(&mut ts_fallback, Some(phantom_reset), now, false, None);
        assert!(ts_fallback.rolling_reset);

        // 一旦真实点火激活（window_active == Some(true)），立即关闭 rolling_reset 并排期至新重置点 + 3s
        let real_reset = now + 18_000;
        observe_five_hour_reset(&mut ts, Some(real_reset), now + 2, false, Some(true));
        assert!(!ts.rolling_reset);
        let next_due = compute_next_ignition_due_for_client(
            &cfg,
            "antigravity",
            &ts,
            Some(real_reset),
            now + 2,
        );
        assert_eq!(next_due, Some(real_reset + cfg.ignition.grace_seconds as i64));
    }

    #[test]
    fn overnight_active_five_hour_window_respects_post_morning_reset_time() {
        let mut cfg = LamplighterConfig::default();
        cfg.ignition_for_client_mut("antigravity").start_hour = 7;
        cfg.ignition_for_client_mut("antigravity").end_hour = 22;
        cfg.ignition_for_client_mut("antigravity").end_grace_minutes = 30;
        cfg.ignition_for_client_mut("antigravity").grace_seconds = 3;

        let dt_0300 = Local
            .with_ymd_and_hms(2026, 12, 17, 3, 0, 0)
            .single()
            .unwrap();
        let dt_0700 = Local
            .with_ymd_and_hms(2026, 12, 17, 7, 0, 0)
            .single()
            .unwrap();
        let dt_0800 = Local
            .with_ymd_and_hms(2026, 12, 17, 8, 0, 0)
            .single()
            .unwrap();
        let dt_0305 = Local
            .with_ymd_and_hms(2026, 12, 17, 3, 5, 0)
            .single()
            .unwrap();

        let ts_active = IgnitionTargetState {
            rolling_reset: false,
            ..Default::default()
        };
        // 03:00 观测到窗口 08:00 才重置 -> 排期应为 08:00:03，而不是早于重置点的 07:00
        assert_eq!(
            compute_next_ignition_due_for_client(
                &cfg,
                "antigravity",
                &ts_active,
                Some(dt_0800.timestamp()),
                dt_0300.timestamp(),
            ),
            Some(dt_0800.timestamp() + 3)
        );
        // 03:00 观测到窗口 03:05 即重置 -> 处于夜间休眠期，应推迟至 07:00:00
        assert_eq!(
            compute_next_ignition_due_for_client(
                &cfg,
                "antigravity",
                &ts_active,
                Some(dt_0305.timestamp()),
                dt_0300.timestamp(),
            ),
            Some(dt_0700.timestamp())
        );
        // 03:00 观测到未激活浮动占位（rolling_reset = true）-> 等待 07:00:00 立即点火
        let ts_rolling = IgnitionTargetState {
            rolling_reset: true,
            ..Default::default()
        };
        assert_eq!(
            compute_next_ignition_due_for_client(
                &cfg,
                "antigravity",
                &ts_rolling,
                Some(dt_0800.timestamp()),
                dt_0300.timestamp(),
            ),
            Some(dt_0700.timestamp())
        );
    }
}
