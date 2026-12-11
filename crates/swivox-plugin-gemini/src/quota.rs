//! `/Applications/Gemini.app`（`com.google.GeminiMacOS`）独立额度查询与原生 Protobuf 编解码实现。
//!
//! 严格对齐 `Gemini.app` 内置 `UsageLimitsServiceImpl`：
//! - 服务端：`POST https://robinfrontend-pa.googleapis.com/$rpc/assistant.mobile.robin.RobinService/GetUsageInfo`
//! - 协议：`Content-Type: application/x-protobuf`（`GetUsageInfoRequest` -> `GetUsageInfoResponse`）
//! - 独立额度池（与 Antigravity `cloudcode-pa` 完全物理独立）：
//!   - `GXU_FIVE_HOURLY` (1) -> Gemini 独立 5 小时额度窗口（`pct_used` 0..=100，`window_refreshes_at`）
//!   - `GXU_WEEKLY` (2) -> Gemini 独立 7 天周额度窗口（`pct_used` 0..=100，`window_refreshes_at`）
//!   - `OVERAGE_CREDITS` (3) -> AI 超额积分池（`credits_remaining`、`use_overage_ai_credits`）
//!   - `user_tier` -> `TIER_BASIC` / `TIER_LITE` / `TIER_PRO` / `TIER_ULTRA` / `TIER_EXPANDED` / `TIER_NEON`

use anyhow::{Context, bail};
use chrono::Utc;
use serde::{Deserialize, Deserializer, Serialize};

use crate::oauth::build_gemini_http_client;

pub const ROBIN_GET_USAGE_INFO_URL: &str =
    "https://robinfrontend-pa.googleapis.com/$rpc/assistant.mobile.robin.RobinService/GetUsageInfo";
const GEMINI_MACOS_USER_AGENT: &str = "Gemini/1.153.4.1690 (com.google.GeminiMacOS; macOS)";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiGxuWindow {
    /// 剩余额度百分比 (`0.0 ..= 100.0`)
    pub remaining_percent: f64,
    /// 已用额度百分比 (`0.0 ..= 100.0`)
    pub used_percent: f64,
    /// 窗口重置时间（Unix 秒）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<i64>,
    /// 剩余 GXU 单位（若服务端返回非零上限）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_units: Option<i64>,
    /// 窗口总 GXU 上限（若服务端返回非零上限）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap_units: Option<i64>,
    /// 服务端返回的池标题（如 "5 小时用量上限" / "5-hour limit"）
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiOverageCredits {
    pub credits_remaining: i64,
    #[serde(default)]
    pub use_overage_ai_credits: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiQuotaSnapshot {
    /// 归一化订阅等级：`"ULTRA"` | `"PRO"` | `"LITE"` | `"BASIC"` | `"EXPANDED"` | `"NEON"`
    #[serde(default)]
    pub subscription_tier: String,
    /// 原始枚举名（如 `"TIER_PRO"`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_tier_name: Option<String>,
    /// Gemini 独立 5 小时额度窗口（`GXU_FIVE_HOURLY`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub five_hour: Option<GeminiGxuWindow>,
    /// Gemini 独立 7 天周额度窗口（`GXU_WEEKLY`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly: Option<GeminiGxuWindow>,
    /// AI 超额积分余额（`OVERAGE_CREDITS`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overage_credits: Option<GeminiOverageCredits>,
    /// 服务端说明文案（`UsageInfoBody.description`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_description: Option<String>,
    #[serde(default)]
    pub fetched_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch_error: Option<String>,
}

/// 兼容反序列化：若旧版 `accounts.json` 中缓存的是早期误用的 Antigravity `groups` 配额结构，
/// 自动将其丢弃并置为 `None`，绝不触发状态文件隔离告警，也不混显 Antigravity 额度。
pub fn deserialize_optional_gemini_quota<'de, D>(
    deserializer: D,
) -> Result<Option<GeminiQuotaSnapshot>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt_val = Option::<serde_json::Value>::deserialize(deserializer)?;
    let Some(val) = opt_val else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    // 旧版 Antigravity 快照含有 `groups` 数组且不含原生 `rawTierName` / `fiveHour` / `weekly`
    if val.get("groups").is_some()
        && val.get("fiveHour").is_none()
        && val.get("weekly").is_none()
        && val.get("rawTierName").is_none()
    {
        return Ok(None);
    }
    Ok(serde_json::from_value::<GeminiQuotaSnapshot>(val).ok())
}

pub fn map_robin_user_tier(enum_val: u64) -> (&'static str, &'static str) {
    match enum_val {
        2 => ("PRO", "TIER_PRO"),
        3 => ("ULTRA", "TIER_ULTRA"),
        4 => ("LITE", "TIER_LITE"),
        5 => ("EXPANDED", "TIER_EXPANDED"),
        6 => ("NEON", "TIER_NEON"),
        1 => ("BASIC", "TIER_BASIC"),
        _ => ("BASIC", "USER_TIER_UNSPECIFIED"),
    }
}

pub fn format_gemini_tier_badge(tier: &str) -> &'static str {
    match tier.trim().to_ascii_uppercase().as_str() {
        "ULTRA" => "Google AI Ultra",
        "PRO" => "Google AI Pro",
        "LITE" => "Google AI Lite",
        "EXPANDED" => "Gemini Expanded",
        "NEON" => "Gemini Neon",
        _ => "Gemini Basic",
    }
}

/// 请求 `https://robinfrontend-pa.googleapis.com/$rpc/assistant.mobile.robin.RobinService/GetUsageInfo`
/// 获取指定账号的独立 Gemini 5h / 7d 额度与 AI 积分快照。
pub async fn fetch_native_gemini_quota(
    access_token: &str,
    proxy_url: Option<&str>,
) -> anyhow::Result<GeminiQuotaSnapshot> {
    let token = access_token.trim();
    if token.is_empty() {
        bail!("Gemini Access Token 为空，请先完成 OAuth 登录");
    }
    let http = build_gemini_http_client(proxy_url, 20)?;
    let resp = http
        .post(ROBIN_GET_USAGE_INFO_URL)
        .bearer_auth(token)
        .header("Content-Type", "application/x-protobuf")
        .header("Accept", "application/x-protobuf")
        .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
        .header("User-Agent", GEMINI_MACOS_USER_AGENT)
        // 空 proto3 GetUsageInfoRequest 消息体
        .body(Vec::<u8>::new())
        .send()
        .await
        .context("请求 Gemini GetUsageInfo 额度接口网络失败（请检查 Gemini 隔离代理设置）")?;

    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .context("读取 Gemini GetUsageInfo 响应字节流失败")?;

    if !status.is_success() {
        let preview = String::from_utf8_lossy(&bytes);
        let compact: String = preview.chars().take(240).collect();
        if status.as_u16() == 401 || status.as_u16() == 403 {
            bail!(
                "Gemini 独立额度接口鉴权失败 (HTTP {status})：当前账号令牌缺少 Gemini.app 原生权限或已失效，请点击「重新授权」。({compact})"
            );
        }
        bail!("Gemini 独立额度接口返回异常 (HTTP {status}): {compact}");
    }

    let mut snap = decode_get_usage_info_response(&bytes)?;
    snap.fetched_at = Utc::now().timestamp();
    Ok(snap)
}

// ============================================================================
// 零外部依赖 Proto3 二进制 Wire 解码器（精确对应 GetUsageInfoResponse 架构）
// ============================================================================

fn read_varint(buf: &[u8], pos: &mut usize) -> anyhow::Result<u64> {
    let mut result = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() {
        let byte = buf[*pos];
        *pos += 1;
        result |= u64::from(byte & 0x7f) << shift;
        if (byte & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
        if shift >= 64 {
            bail!("Protobuf varint 溢出");
        }
    }
    bail!("Protobuf 数据截断（读取 varint 时遇到 EOF）")
}

fn read_length_delimited<'a>(buf: &'a [u8], pos: &mut usize) -> anyhow::Result<&'a [u8]> {
    let len = usize::try_from(read_varint(buf, pos)?).context("Protobuf 字段长度溢出")?;
    if *pos + len > buf.len() {
        bail!("Protobuf 长度字段越界 ({} + {} > {})", *pos, len, buf.len());
    }
    let slice = &buf[*pos..*pos + len];
    *pos += len;
    Ok(slice)
}

fn skip_wire_value(buf: &[u8], pos: &mut usize, wire_type: u32) -> anyhow::Result<()> {
    match wire_type {
        0 => {
            let _ = read_varint(buf, pos)?;
        }
        1 => {
            if *pos + 8 > buf.len() {
                bail!("Protobuf 64-bit 字段越界");
            }
            *pos += 8;
        }
        2 => {
            let _ = read_length_delimited(buf, pos)?;
        }
        5 => {
            if *pos + 4 > buf.len() {
                bail!("Protobuf 32-bit 字段越界");
            }
            *pos += 4;
        }
        other => bail!("不支持的 Protobuf wire_type: {other}"),
    }
    Ok(())
}

fn decode_protobuf_timestamp_seconds(buf: &[u8]) -> anyhow::Result<Option<i64>> {
    let mut pos = 0usize;
    let mut seconds: Option<i64> = None;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field_num = tag >> 3;
        let wire_type = (tag & 0x07) as u32;
        if field_num == 1 && wire_type == 0 {
            seconds = Some(read_varint(buf, &mut pos)? as i64);
        } else {
            skip_wire_value(buf, &mut pos, wire_type)?;
        }
    }
    Ok(seconds.filter(|s| *s > 0))
}

fn decode_gxu_pool(buf: &[u8]) -> anyhow::Result<GeminiGxuWindow> {
    let mut pos = 0usize;
    let mut reset_at = None;
    let mut pct_used_opt: Option<f64> = None;
    let mut title = String::new();
    let mut remaining_opt: Option<i64> = None;
    let mut cap_opt: Option<i64> = None;

    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field_num = tag >> 3;
        let wire_type = (tag & 0x07) as u32;
        match (field_num, wire_type) {
            // 1: window_refreshes_at (google.protobuf.Timestamp)
            (1, 2) => {
                let sub = read_length_delimited(buf, &mut pos)?;
                reset_at = decode_protobuf_timestamp_seconds(sub)?;
            }
            // 2: pct_used (IEEE 754 float32 in 0.0..=100.0; 兼容 float64 或 varint)
            (2, 5) => {
                if pos + 4 > buf.len() {
                    bail!("GxuPool.pct_used float32 越界");
                }
                let arr: [u8; 4] = buf[pos..pos + 4].try_into().unwrap();
                pos += 4;
                pct_used_opt = Some(f64::from(f32::from_le_bytes(arr)));
            }
            (2, 1) => {
                if pos + 8 > buf.len() {
                    bail!("GxuPool.pct_used float64 越界");
                }
                let arr: [u8; 8] = buf[pos..pos + 8].try_into().unwrap();
                pos += 8;
                pct_used_opt = Some(f64::from_le_bytes(arr));
            }
            (2, 0) => {
                pct_used_opt = Some(read_varint(buf, &mut pos)? as f64);
            }
            // 3: title (string)
            (3, 2) => {
                let s = read_length_delimited(buf, &mut pos)?;
                title = String::from_utf8_lossy(s).trim().to_string();
            }
            // 5: remaining (int64)
            (5, 0) => {
                remaining_opt = Some(read_varint(buf, &mut pos)? as i64);
            }
            // 6: cap (int64)
            (6, 0) => {
                cap_opt = Some(read_varint(buf, &mut pos)? as i64);
            }
            _ => skip_wire_value(buf, &mut pos, wire_type)?,
        }
    }

    let used_percent = if let Some(pct) = pct_used_opt.filter(|v| v.is_finite()) {
        pct.clamp(0.0, 100.0)
    } else if let (Some(rem), Some(cap)) = (remaining_opt, cap_opt.filter(|c| *c > 0)) {
        let rem_clamped = rem.clamp(0, cap);
        ((cap - rem_clamped) as f64 / cap as f64 * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let remaining_percent = (100.0 - used_percent).clamp(0.0, 100.0);

    Ok(GeminiGxuWindow {
        remaining_percent,
        used_percent,
        reset_at,
        remaining_units: remaining_opt,
        cap_units: cap_opt.filter(|c| *c > 0),
        title,
    })
}

fn decode_overage_credit_pool(buf: &[u8]) -> anyhow::Result<GeminiOverageCredits> {
    let mut pos = 0usize;
    let mut expires_at = None;
    let mut credits_remaining = 0i64;
    let mut use_overage_ai_credits = false;
    let mut title = String::new();

    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field_num = tag >> 3;
        let wire_type = (tag & 0x07) as u32;
        match (field_num, wire_type) {
            (1, 2) => {
                let sub = read_length_delimited(buf, &mut pos)?;
                expires_at = decode_protobuf_timestamp_seconds(sub)?;
            }
            (2, 0) => {
                credits_remaining = read_varint(buf, &mut pos)? as i64;
            }
            (3, 0) => {
                use_overage_ai_credits = read_varint(buf, &mut pos)? != 0;
            }
            (4, 2) => {
                let s = read_length_delimited(buf, &mut pos)?;
                title = String::from_utf8_lossy(s).trim().to_string();
            }
            _ => skip_wire_value(buf, &mut pos, wire_type)?,
        }
    }

    Ok(GeminiOverageCredits {
        credits_remaining,
        use_overage_ai_credits,
        expires_at,
        title,
    })
}

fn decode_usage_entry(
    buf: &[u8],
) -> anyhow::Result<(u64, Option<GeminiGxuWindow>, Option<GeminiOverageCredits>)> {
    let mut pos = 0usize;
    let mut pool_type = 0u64;
    let mut gxu = None;
    let mut credits = None;

    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field_num = tag >> 3;
        let wire_type = (tag & 0x07) as u32;
        match (field_num, wire_type) {
            // 1: budget_pool_type (1 = GXU_FIVE_HOURLY, 2 = GXU_WEEKLY, 3 = OVERAGE_CREDITS)
            (1, 0) => {
                pool_type = read_varint(buf, &mut pos)?;
            }
            // 2: gxu (GxuPool)
            (2, 2) => {
                let sub = read_length_delimited(buf, &mut pos)?;
                gxu = Some(decode_gxu_pool(sub)?);
            }
            // 3: credits (OverageCreditPool)
            (3, 2) => {
                let sub = read_length_delimited(buf, &mut pos)?;
                credits = Some(decode_overage_credit_pool(sub)?);
            }
            _ => skip_wire_value(buf, &mut pos, wire_type)?,
        }
    }

    Ok((pool_type, gxu, credits))
}

fn decode_usage_info_body_description(buf: &[u8]) -> anyhow::Result<Option<String>> {
    let mut pos = 0usize;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field_num = tag >> 3;
        let wire_type = (tag & 0x07) as u32;
        if field_num == 1 && wire_type == 2 {
            let s = read_length_delimited(buf, &mut pos)?;
            let text = String::from_utf8_lossy(s).trim().to_string();
            if !text.is_empty() {
                return Ok(Some(text));
            }
        } else {
            skip_wire_value(buf, &mut pos, wire_type)?;
        }
    }
    Ok(None)
}

/// 解码 `Assistant_Mobile_Robin_Quota_GetUsageInfoResponse` 二进制 Protobuf 负载。
pub fn decode_get_usage_info_response(buf: &[u8]) -> anyhow::Result<GeminiQuotaSnapshot> {
    let mut pos = 0usize;
    let mut tier_enum = 0u64;
    let mut five_hour = None;
    let mut weekly = None;
    let mut overage_credits = None;
    let mut summary_description = None;

    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field_num = tag >> 3;
        let wire_type = (tag & 0x07) as u32;
        match (field_num, wire_type) {
            // 2: user_tier (Assistant_Mobile_Robin_Quota_UserTier)
            (2, 0) => {
                tier_enum = read_varint(buf, &mut pos)?;
            }
            // 3: repeated Assistant_Mobile_Robin_Quota_Usage
            (3, 2) => {
                let sub = read_length_delimited(buf, &mut pos)?;
                let (pool_type, gxu, credits) = decode_usage_entry(sub)?;
                match pool_type {
                    1 => {
                        if let Some(w) = gxu {
                            five_hour = Some(w);
                        }
                    }
                    2 => {
                        if let Some(w) = gxu {
                            weekly = Some(w);
                        }
                    }
                    3 => {
                        if let Some(c) = credits {
                            overage_credits = Some(c);
                        }
                    }
                    _ => {}
                }
            }
            // 4: body (UsageInfoBody)
            (4, 2) => {
                let sub = read_length_delimited(buf, &mut pos)?;
                summary_description = decode_usage_info_body_description(sub)?;
            }
            _ => skip_wire_value(buf, &mut pos, wire_type)?,
        }
    }

    let (norm_tier, raw_name) = map_robin_user_tier(tier_enum);
    Ok(GeminiQuotaSnapshot {
        subscription_tier: norm_tier.to_string(),
        raw_tier_name: Some(raw_name.to_string()),
        five_hour,
        weekly,
        overage_credits,
        summary_description,
        fetched_at: Utc::now().timestamp(),
        fetch_error: None,
    })
}
