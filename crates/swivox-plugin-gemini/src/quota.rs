//! `/Applications/Gemini.app`（`com.google.GeminiMacOS`）独立额度与订阅等级原生 HTTP/2 gRPC 实现。
//!
//! 严格对齐 `Gemini.app` 内置 `UsageLimitsServiceImpl` 及社区验证协议（`ShawTim/gemini-app2api` / `steipete/CodexBar`）：
//! - 上游源站：`https://robinfrontend-pa.googleapis.com`（原生 HTTP/2 gRPC，`ALPN = ["h2"]`，`content-type: application/grpc`）
//! - 额度 RPC：`POST /assistant.mobile.robin.RobinService/GetUsageInfo`
//!   - 请求负载：空 `GetUsageInfoRequest`（5 字节 gRPC 帧 `[0, 0, 0, 0, 0]`）
//!   - 响应 `GetUsageInfoResponse`：
//!     - `repeated field 3` (`Usage` 分组)：`field 1` 为 `group_type`（`1 = GXU_FIVE_HOURLY`、`2 = GXU_WEEKLY`、`3 = OVERAGE_CREDITS`），
//!       `repeated field 2` 为一条或多条 `GxuPool` 行（`field 1` `window_refreshes_at`、`field 2` `pct_used` **`0.0..=1.0` float32 比例**、`field 3` `title`），
//!       `field 3` 为 `OverageCreditPool`。
//! - 订阅等级 RPC：`POST /assistant.mobile.robin.RobinService/GetUserStatus`
//!   - 请求负载：`RequestMetadata`（`client_type = 21`、`ui_source = 1`、声明能力 `529 = ENABLE_USER_SUBSCRIPTION_TIER`）
//!   - 响应 `field 21` (`user_subscription_tier`)：`1 = FREE (BASIC_USER)`、`2 = PRO (TIER1)`、`3 = ULTRA (TIER2)`、`4 = PLUS (LITE_USER)`、`5 = ULTRA_NEON (TIER_NEON)`
//!     （修正 `GetUsageInfo.user_tier` 对免费账号也常返回 `TIER1` 的上游偏差）。

use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

use anyhow::{Context, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use bytes::Bytes;
use chrono::Utc;
use rustls::pki_types::ServerName;
use serde::{Deserialize, Deserializer, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use url::Url;

pub const ROBIN_GRPC_ORIGIN: &str = "https://robinfrontend-pa.googleapis.com";
pub const ROBIN_GET_USAGE_INFO_RPC: &str = "/assistant.mobile.robin.RobinService/GetUsageInfo";
pub const ROBIN_GET_USER_STATUS_RPC: &str = "/assistant.mobile.robin.RobinService/GetUserStatus";

const GEMINI_MACOS_CLIENT_VERSION: &str = "1.153.4.1690";
const GEMINI_MACOS_USER_AGENT: &str = "Gemini/1.153.4.1690 (com.google.GeminiMacOS; macOS)";
const MAX_GRPC_RESPONSE_BYTES: usize = 1024 * 1024;
const SUBSCRIPTION_CAPABILITY_USER_TIER: u64 = 529;

thread_local! {
    static TEST_ROBIN_GRPC_ORIGIN: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
pub fn set_robin_grpc_origin_for_tests(origin: Option<String>) -> Option<String> {
    TEST_ROBIN_GRPC_ORIGIN.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), origin))
}

fn effective_robin_grpc_origin() -> String {
    TEST_ROBIN_GRPC_ORIGIN
        .with(|slot| slot.borrow().clone())
        .unwrap_or_else(|| ROBIN_GRPC_ORIGIN.to_string())
}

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
    /// 服务端返回的池标题（如 "Current usage" / "Weekly limit"）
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
    /// 归一化订阅等级：`"ULTRA"` | `"ULTRA_NEON"` | `"PRO"` | `"PLUS"` | `"LITE"` | `"FREE"` | `"BASIC"` | `"EXPANDED"` | `"NEON"`
    #[serde(default)]
    pub subscription_tier: String,
    /// 原始枚举名（如 `"TIER1"` / `"TIER2"` / `"BASIC_USER"` / `"LITE_USER"`）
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
        4 => ("PLUS", "TIER_LITE"),
        5 => ("EXPANDED", "TIER_EXPANDED"),
        6 => ("NEON", "TIER_NEON"),
        1 => ("FREE", "TIER_BASIC"),
        _ => ("BASIC", "USER_TIER_UNSPECIFIED"),
    }
}

pub fn map_user_status_subscription_tier(enum_val: u64) -> Option<(&'static str, &'static str)> {
    match enum_val {
        1 => Some(("FREE", "BASIC_USER")),
        2 => Some(("PRO", "TIER1")),
        3 => Some(("ULTRA", "TIER2")),
        4 => Some(("PLUS", "LITE_USER")),
        5 => Some(("ULTRA_NEON", "TIER_NEON")),
        _ => None,
    }
}

pub fn format_gemini_tier_badge(tier: &str) -> &'static str {
    match tier.trim().to_ascii_uppercase().as_str() {
        "ULTRA" | "ULTRA_NEON" => "Google AI Ultra",
        "PRO" => "Google AI Pro",
        "PLUS" | "LITE" => "Google AI Plus",
        "FREE" => "Gemini Free",
        "EXPANDED" => "Gemini Expanded",
        "NEON" => "Gemini Neon",
        _ => "Gemini Basic",
    }
}

// ============================================================================
// gRPC 5 字节帧封装与原生 HTTP/2 + 代理隧道（Direct / HTTP CONNECT / SOCKS5）传输层
// ============================================================================

pub fn frame_grpc_unary_message(payload: &[u8]) -> Vec<u8> {
    let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(5 + payload.len());
    out.push(0u8); // compressed_flag = 0
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

pub fn unframe_grpc_unary_message(buf: &[u8]) -> anyhow::Result<Vec<u8>> {
    if buf.len() < 5 {
        bail!("Gemini gRPC 响应帧不完整（长度 {} < 5 字节）", buf.len());
    }
    let compressed = buf[0];
    if compressed != 0 {
        bail!("不支持压缩的 Gemini gRPC 响应帧 (compressed={compressed})");
    }
    let msg_len = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
    if msg_len > MAX_GRPC_RESPONSE_BYTES {
        bail!("Gemini gRPC 响应消息体超过上限 ({msg_len} bytes)");
    }
    if buf.len() < 5 + msg_len {
        bail!(
            "Gemini gRPC 响应消息体截断（声明 {} 字节，实际 {} 字节）",
            msg_len,
            buf.len() - 5
        );
    }
    if buf.len() > 5 + msg_len {
        bail!(
            "Gemini gRPC 单元调用返回了多余帧字节（预期 {} 字节，实际 {} 字节）",
            5 + msg_len,
            buf.len()
        );
    }
    Ok(buf[5..5 + msg_len].to_vec())
}

trait AsyncIoStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> AsyncIoStream for T {}

struct BoxedStream(Box<dyn AsyncIoStream>);

impl AsyncRead for BoxedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for BoxedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut *self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.0).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut *self.0).poll_shutdown(cx)
    }
}

fn build_rustls_root_store() -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for cert in native.certs {
        let _ = roots.add(cert);
    }
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    roots
}

fn h2_tls_client_config() -> Arc<rustls::ClientConfig> {
    static H2_TLS: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    H2_TLS
        .get_or_init(|| {
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("valid TLS protocol versions")
                .with_root_certificates(build_rustls_root_store())
                .with_no_client_auth();
            cfg.alpn_protocols = vec![b"h2".to_vec()];
            Arc::new(cfg)
        })
        .clone()
}

fn http1_proxy_tls_client_config() -> Arc<rustls::ClientConfig> {
    static PROXY_TLS: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    PROXY_TLS
        .get_or_init(|| {
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("valid TLS protocol versions")
                .with_root_certificates(build_rustls_root_store())
                .with_no_client_auth();
            cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
            Arc::new(cfg)
        })
        .clone()
}

fn resolve_effective_quota_proxy_spec(proxy_url: Option<&str>) -> Option<String> {
    if let Some(explicit) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(explicit.to_string());
    }
    swivox_core::network_proxies::resolve_client_proxy_spec("gemini_ignition")
        .or_else(|| swivox_core::network_proxies::resolve_client_proxy_spec("gemini_app"))
}

fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim_matches(|c| c == '[' || c == ']');
    trimmed.eq_ignore_ascii_case("localhost")
        || trimmed == "127.0.0.1"
        || trimmed == "::1"
}

async fn establish_http_connect_tunnel(
    proxy: &Url,
    target_host: &str,
    target_port: u16,
) -> anyhow::Result<BoxedStream> {
    let proxy_host = proxy
        .host_str()
        .context("Gemini HTTP 代理 URL 缺少主机名")?
        .trim_matches(|c| c == '[' || c == ']');
    let proxy_port = proxy
        .port_or_known_default()
        .unwrap_or(if proxy.scheme() == "https" { 443 } else { 80 });

    let tcp = TcpStream::connect((proxy_host, proxy_port))
        .await
        .with_context(|| format!("连接 Gemini 代理 {proxy_host}:{proxy_port} 失败"))?;
    let _ = tcp.set_nodelay(true);

    let mut stream: BoxedStream = if proxy.scheme().eq_ignore_ascii_case("https") {
        let sni = ServerName::try_from(proxy_host.to_string())
            .map_err(|_| anyhow::anyhow!("代理主机名无效: {proxy_host}"))?;
        let tls = TlsConnector::from(http1_proxy_tls_client_config())
            .connect(sni, tcp)
            .await
            .with_context(|| format!("与 HTTPS 代理 {proxy_host}:{proxy_port} TLS 握手失败"))?;
        BoxedStream(Box::new(tls))
    } else {
        BoxedStream(Box::new(tcp))
    };

    let authority = if target_host.contains(':') && !target_host.starts_with('[') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };

    let mut connect_req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if !proxy.username().is_empty() || proxy.password().is_some() {
        let user = percent_decode_str(proxy.username());
        let pass = percent_decode_str(proxy.password().unwrap_or(""));
        let token = BASE64_STD.encode(format!("{user}:{pass}").as_bytes());
        connect_req.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
    }
    connect_req.push_str("\r\n");

    stream
        .write_all(connect_req.as_bytes())
        .await
        .context("向 HTTP 代理发送 CONNECT 请求失败")?;
    stream.flush().await.ok();

    // 逐字节读取直至 `\r\n\r\n`，确保绝不预读后续 TLS ClientHello / HTTP/2 帧字节
    let mut header_buf = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    while !header_buf.ends_with(b"\r\n\r\n") {
        if header_buf.len() >= 16 * 1024 {
            bail!("HTTP 代理 CONNECT 响应头过长");
        }
        let n = stream
            .read(&mut byte)
            .await
            .context("读取 HTTP 代理 CONNECT 响应失败")?;
        if n == 0 {
            bail!("HTTP 代理在完成 CONNECT 隧道前关闭了连接");
        }
        header_buf.push(byte[0]);
    }

    let head_str = String::from_utf8_lossy(&header_buf);
    let status_line = head_str.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if status_code != 200 {
        bail!("HTTP 代理拒绝 CONNECT 隧道 ({status_line})");
    }

    Ok(stream)
}

async fn establish_socks5_tunnel(
    proxy: &Url,
    target_host: &str,
    target_port: u16,
) -> anyhow::Result<BoxedStream> {
    let proxy_host = proxy
        .host_str()
        .context("Gemini SOCKS5 代理 URL 缺少主机名")?
        .trim_matches(|c| c == '[' || c == ']');
    let proxy_port = proxy.port().unwrap_or(1080);

    let mut tcp = TcpStream::connect((proxy_host, proxy_port))
        .await
        .with_context(|| format!("连接 SOCKS5 代理 {proxy_host}:{proxy_port} 失败"))?;
    let _ = tcp.set_nodelay(true);

    let has_auth = !proxy.username().is_empty() || proxy.password().is_some();
    if has_auth {
        tcp.write_all(&[0x05, 0x02, 0x00, 0x02]).await?;
    } else {
        tcp.write_all(&[0x05, 0x01, 0x00]).await?;
    }

    let mut choice = [0u8; 2];
    tcp.read_exact(&mut choice)
        .await
        .context("读取 SOCKS5 握手响应失败")?;
    if choice[0] != 0x05 {
        bail!("SOCKS5 代理返回了非法协议版本: {}", choice[0]);
    }
    match choice[1] {
        0x00 => {}
        0x02 if has_auth => {
            let user = percent_decode_str(proxy.username());
            let pass = percent_decode_str(proxy.password().unwrap_or(""));
            if user.len() > 255 || pass.len() > 255 {
                bail!("SOCKS5 用户名或密码长度超过 255 字节");
            }
            let mut auth_pkt = Vec::with_capacity(3 + user.len() + pass.len());
            auth_pkt.push(0x01);
            auth_pkt.push(user.len() as u8);
            auth_pkt.extend_from_slice(user.as_bytes());
            auth_pkt.push(pass.len() as u8);
            auth_pkt.extend_from_slice(pass.as_bytes());
            tcp.write_all(&auth_pkt).await?;
            let mut auth_res = [0u8; 2];
            tcp.read_exact(&mut auth_res).await?;
            if auth_res[1] != 0x00 {
                bail!("SOCKS5 代理用户名/密码认证失败");
            }
        }
        other => bail!("SOCKS5 代理拒绝认证方式 (method=0x{other:02x})"),
    }

    let clean_target = target_host.trim_matches(|c| c == '[' || c == ']');
    let mut req = Vec::with_capacity(7 + clean_target.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]); // VER=5, CMD=CONNECT, RSV=0
    if let Ok(ip) = clean_target.parse::<IpAddr>() {
        match ip {
            IpAddr::V4(v4) => {
                req.push(0x01);
                req.extend_from_slice(&v4.octets());
            }
            IpAddr::V6(v6) => {
                req.push(0x04);
                req.extend_from_slice(&v6.octets());
            }
        }
    } else {
        if clean_target.len() > 255 {
            bail!("目标域名过长: {clean_target}");
        }
        req.push(0x03);
        req.push(clean_target.len() as u8);
        req.extend_from_slice(clean_target.as_bytes());
    }
    req.extend_from_slice(&target_port.to_be_bytes());
    tcp.write_all(&req).await?;

    let mut rep_head = [0u8; 4];
    tcp.read_exact(&mut rep_head)
        .await
        .context("读取 SOCKS5 CONNECT 响应失败")?;
    if rep_head[0] != 0x05 || rep_head[1] != 0x00 {
        bail!("SOCKS5 CONNECT 失败 (reply=0x{:02x})", rep_head[1]);
    }
    match rep_head[3] {
        0x01 => {
            let mut skip = [0u8; 4 + 2];
            tcp.read_exact(&mut skip).await?;
        }
        0x04 => {
            let mut skip = [0u8; 16 + 2];
            tcp.read_exact(&mut skip).await?;
        }
        0x03 => {
            let mut len_b = [0u8; 1];
            tcp.read_exact(&mut len_b).await?;
            let mut skip = vec![0u8; (len_b[0] as usize) + 2];
            tcp.read_exact(&mut skip).await?;
        }
        other => bail!("SOCKS5 返回未知地址类型: 0x{other:02x}"),
    }

    Ok(BoxedStream(Box::new(tcp)))
}

fn percent_decode_str(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn connect_transport_stream(
    origin_url: &Url,
    proxy_spec: Option<&str>,
) -> anyhow::Result<BoxedStream> {
    let target_host = origin_url
        .host_str()
        .context("Robin gRPC 源站缺少主机名")?
        .trim_matches(|c| c == '[' || c == ']');
    let default_port = if origin_url.scheme().eq_ignore_ascii_case("https") {
        443
    } else {
        80
    };
    let target_port = origin_url.port().unwrap_or(default_port);

    let effective_proxy = match proxy_spec {
        Some(s) if s.eq_ignore_ascii_case("direct") => None,
        // 显式传入的代理（包含本地单元测试模拟代理）直接生效；仅自动探测的全局代理对本机回环源站自动直连绕过
        Some(explicit) => Some(explicit.to_string()),
        None => {
            if is_loopback_host(target_host) {
                None
            } else {
                resolve_effective_quota_proxy_spec(None)
                    .filter(|s| !s.eq_ignore_ascii_case("direct"))
            }
        }
    };

    let raw_stream = match effective_proxy {
        Some(raw_proxy) => {
            let parsed_proxy = Url::parse(raw_proxy.trim())
                .with_context(|| format!("无效的 Gemini 代理地址: {raw_proxy}"))?;
            match parsed_proxy.scheme().to_ascii_lowercase().as_str() {
                "http" | "https" => {
                    establish_http_connect_tunnel(&parsed_proxy, target_host, target_port).await?
                }
                "socks5" | "socks5h" => {
                    establish_socks5_tunnel(&parsed_proxy, target_host, target_port).await?
                }
                other => bail!("不支持的 Gemini 代理协议: {other}"),
            }
        }
        None => {
            let tcp = TcpStream::connect((target_host, target_port))
                .await
                .with_context(|| format!("连接 {target_host}:{target_port} 失败"))?;
            let _ = tcp.set_nodelay(true);
            BoxedStream(Box::new(tcp))
        }
    };

    if origin_url.scheme().eq_ignore_ascii_case("https") {
        let sni = ServerName::try_from(target_host.to_string())
            .map_err(|_| anyhow::anyhow!("无效的 TLS 目标主机名: {target_host}"))?;
        let tls = TlsConnector::from(h2_tls_client_config())
            .connect(sni, raw_stream)
            .await
            .with_context(|| {
                format!("与 {target_host}:{target_port} 建立 HTTP/2 TLS 握手失败（请检查代理连通性）")
            })?;
        Ok(BoxedStream(Box::new(tls)))
    } else {
        Ok(raw_stream)
    }
}

async fn call_robin_grpc_unary(
    origin: &str,
    rpc_path: &str,
    access_token: &str,
    req_protobuf: &[u8],
    proxy_url: Option<&str>,
    timeout_secs: u64,
) -> anyhow::Result<Vec<u8>> {
    let origin_trimmed = origin.trim_end_matches('/');
    let origin_url =
        Url::parse(origin_trimmed).with_context(|| format!("无效的 Robin 源站 URL: {origin}"))?;
    let full_uri = format!("{origin_trimmed}{rpc_path}");

    let fut = async {
        let stream = connect_transport_stream(&origin_url, proxy_url).await?;
        let (mut sender, conn) = h2::client::handshake(stream)
            .await
            .context("建立 Robin HTTP/2 gRPC 会话失败")?;
        tokio::spawn(async move {
            let _ = conn.await;
        });

        let timeout_ms = timeout_secs.saturating_mul(1000).max(1000);
        let req = http::Request::builder()
            .method(http::Method::POST)
            .uri(&full_uri)
            .header("authorization", format!("Bearer {access_token}"))
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .header("grpc-timeout", format!("{timeout_ms}m"))
            .header("accept-language", "zh-CN,zh;q=0.9,en;q=0.8")
            .header("user-agent", GEMINI_MACOS_USER_AGENT)
            .body(())
            .context("构造 Robin HTTP/2 gRPC 请求头失败")?;

        let framed_req = frame_grpc_unary_message(req_protobuf);
        let (response_fut, mut send_stream) = sender
            .send_request(req, false)
            .context("发送 Robin HTTP/2 gRPC 请求头失败")?;
        send_stream
            .send_data(Bytes::from(framed_req), true)
            .context("发送 Robin HTTP/2 gRPC 请求帧失败")?;

        let resp = response_fut
            .await
            .context("等待 Robin HTTP/2 gRPC 响应头失败")?;
        let http_status = resp.status().as_u16();
        let mut grpc_status: Option<u32> = resp
            .headers()
            .get("grpc-status")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u32>().ok());
        let mut grpc_message: Option<String> = resp
            .headers()
            .get("grpc-message")
            .and_then(|v| v.to_str().ok())
            .map(percent_decode_str);

        let mut body = resp.into_body();
        let mut raw_body = Vec::new();
        while let Some(chunk_res) = body.data().await {
            let chunk = chunk_res.context("读取 Robin HTTP/2 gRPC 数据流失败")?;
            let _ = body.flow_control().release_capacity(chunk.len());
            if raw_body.len() + chunk.len() > MAX_GRPC_RESPONSE_BYTES + 16 {
                bail!("Gemini gRPC 响应流超过安全大小上限");
            }
            raw_body.extend_from_slice(&chunk);
        }

        if let Some(trailers) = body.trailers().await.context("读取 Robin gRPC trailers 失败")? {
            if let Some(gs) = trailers
                .get("grpc-status")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u32>().ok())
            {
                grpc_status = Some(gs);
            }
            if let Some(gm) = trailers.get("grpc-message").and_then(|v| v.to_str().ok()) {
                grpc_message = Some(percent_decode_str(gm));
            }
        }

        if http_status == 401 || http_status == 403 {
            bail!(
                "Gemini 独立额度接口鉴权失败 (HTTP {http_status})：当前账号令牌缺少 Gemini.app 原生权限或已失效，请点击「重新授权」。"
            );
        }
        if http_status == 429 {
            bail!("Gemini 独立额度接口请求过于频繁 (HTTP 429)，请稍后重试。");
        }
        if http_status != 200 {
            let preview: String = String::from_utf8_lossy(&raw_body).chars().take(180).collect();
            bail!("Gemini 独立额度接口返回异常 (HTTP {http_status}): {preview}");
        }

        match grpc_status {
            Some(0) => {}
            Some(7 | 16) => {
                let detail = grpc_message.unwrap_or_else(|| "Unauthenticated".to_string());
                bail!(
                    "Gemini 独立额度接口鉴权失败 (gRPC {detail})：当前账号令牌已失效或缺少原生权限，请点击「重新授权」。"
                );
            }
            Some(8) => {
                bail!("Gemini 独立额度查询触发频率限制 (gRPC RESOURCE_EXHAUSTED)，请稍后重试。");
            }
            Some(code) => {
                let detail = grpc_message.unwrap_or_else(|| "upstream rejected".to_string());
                bail!("Gemini 独立额度接口返回 gRPC 错误 (code={code}: {detail})");
            }
            None => {
                bail!("Gemini 独立额度接口响应不完整（缺少 grpc-status trailer）");
            }
        }

        unframe_grpc_unary_message(&raw_body)
    };

    tokio::time::timeout(Duration::from_secs(timeout_secs.max(1)), fut)
        .await
        .map_err(|_| anyhow::anyhow!("请求 Gemini 独立额度接口超时（请检查 Gemini 代理连通性）"))?
}

/// 构造只读 `GetUserStatusRequest`，在 `RequestMetadata` (`field 1`) 中声明能力 `529` (`ENABLE_USER_SUBSCRIPTION_TIER`)。
pub fn build_get_user_status_request_protobuf() -> Vec<u8> {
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
    fn push_varint_field(out: &mut Vec<u8>, field_num: u64, val: u64) {
        push_varint(out, field_num << 3);
        push_varint(out, val);
    }
    fn push_len_field(out: &mut Vec<u8>, field_num: u64, payload: &[u8]) {
        push_varint(out, (field_num << 3) | 2);
        push_varint(out, payload.len() as u64);
        out.extend_from_slice(payload);
    }

    let mut meta = Vec::new();
    // field 2: interfaceLanguage { 1: "en" }
    let mut iface_lang = Vec::new();
    push_len_field(&mut iface_lang, 1, b"en");
    push_len_field(&mut meta, 2, &iface_lang);
    // field 3: clientVersion { 1: "1.153.4.1690" }
    let mut ver_msg = Vec::new();
    push_len_field(&mut ver_msg, 1, GEMINI_MACOS_CLIENT_VERSION.as_bytes());
    push_len_field(&mut meta, 3, &ver_msg);
    // field 4: clientType = 21 (macOS / Robin native client)
    push_varint_field(&mut meta, 4, 21);
    // field 5: uiSource = 1
    push_varint_field(&mut meta, 5, 1);
    // field 6: clientCapabilities { 2: packed [529] }
    let mut packed_caps = Vec::new();
    push_varint(&mut packed_caps, SUBSCRIPTION_CAPABILITY_USER_TIER);
    let mut caps_msg = Vec::new();
    push_len_field(&mut caps_msg, 2, &packed_caps);
    push_len_field(&mut meta, 6, &caps_msg);
    // field 7: languageCode = "en"
    push_len_field(&mut meta, 7, b"en");

    let mut req = Vec::new();
    push_len_field(&mut req, 1, &meta);
    req
}

/// 通过原生 HTTP/2 gRPC 并行调用 `RobinService/GetUsageInfo` 与 `RobinService/GetUserStatus`，
/// 获取指定账号的独立 Gemini 5h / 7d 额度、AI 积分与真实订阅等级快照。
pub async fn fetch_native_gemini_quota(
    access_token: &str,
    proxy_url: Option<&str>,
) -> anyhow::Result<GeminiQuotaSnapshot> {
    let token = access_token.trim();
    if token.is_empty() {
        bail!("Gemini Access Token 为空，请先完成 OAuth 登录");
    }

    let origin = effective_robin_grpc_origin();
    let sub_req = build_get_user_status_request_protobuf();

    let (usage_res, sub_res) = tokio::join!(
        call_robin_grpc_unary(&origin, ROBIN_GET_USAGE_INFO_RPC, token, &[], proxy_url, 15),
        call_robin_grpc_unary(
            &origin,
            ROBIN_GET_USER_STATUS_RPC,
            token,
            &sub_req,
            proxy_url,
            12
        )
    );

    let usage_bytes = usage_res?;
    let mut snap = decode_get_usage_info_response(&usage_bytes)?;

    if let Ok(sub_bytes) = sub_res
        && let Ok(Some((norm_tier, raw_name))) = decode_get_user_status_tier(&sub_bytes)
    {
        snap.subscription_tier = norm_tier.to_string();
        snap.raw_tier_name = Some(raw_name.to_string());
    }

    snap.fetched_at = Utc::now().timestamp();
    Ok(snap)
}

// ============================================================================
// 零外部依赖 Proto3 二进制 Wire 解码器（精确对齐 GetUsageInfoResponse / GetUserStatusResponse）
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

/// 将上游 `GxuPool.pct_used` 归一化为 `0.0 ..= 100.0` 百分比：
/// - 真实 Robin `GetUsageInfo` 上游返回 `0.0 ..= 1.0` float32 比例（如 `0.24` 表示已用 `24%`）；
/// - 兼容旧版合成测试中直接传入 `> 1.0001 && <= 100.0` 的百分数。
fn normalize_pct_used_value(raw: f64) -> f64 {
    if !raw.is_finite() || raw <= 0.0 {
        return 0.0;
    }
    if raw <= 1.000_1 {
        (raw * 100.0).clamp(0.0, 100.0)
    } else {
        raw.clamp(0.0, 100.0)
    }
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
            (1, 2) => {
                let sub = read_length_delimited(buf, &mut pos)?;
                reset_at = decode_protobuf_timestamp_seconds(sub)?;
            }
            (2, 5) => {
                if pos + 4 > buf.len() {
                    bail!("GxuPool.pct_used float32 越界");
                }
                let arr: [u8; 4] = buf[pos..pos + 4].try_into().unwrap();
                pos += 4;
                pct_used_opt = Some(normalize_pct_used_value(f64::from(f32::from_le_bytes(arr))));
            }
            (2, 1) => {
                if pos + 8 > buf.len() {
                    bail!("GxuPool.pct_used float64 越界");
                }
                let arr: [u8; 8] = buf[pos..pos + 8].try_into().unwrap();
                pos += 8;
                pct_used_opt = Some(normalize_pct_used_value(f64::from_le_bytes(arr)));
            }
            (2, 0) => {
                pct_used_opt = Some((read_varint(buf, &mut pos)? as f64).clamp(0.0, 100.0));
            }
            (3, 2) => {
                let s = read_length_delimited(buf, &mut pos)?;
                title = String::from_utf8_lossy(s).trim().to_string();
            }
            (5, 0) => {
                remaining_opt = Some(read_varint(buf, &mut pos)? as i64);
            }
            (6, 0) => {
                cap_opt = Some(read_varint(buf, &mut pos)? as i64);
            }
            _ => skip_wire_value(buf, &mut pos, wire_type)?,
        }
    }

    let used_percent = if let Some(pct) = pct_used_opt {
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

fn decode_usage_group(
    buf: &[u8],
) -> anyhow::Result<(u64, Vec<GeminiGxuWindow>, Option<GeminiOverageCredits>)> {
    let mut pos = 0usize;
    let mut pool_type = 0u64;
    let mut gxu_rows = Vec::new();
    let mut credits = None;

    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field_num = tag >> 3;
        let wire_type = (tag & 0x07) as u32;
        match (field_num, wire_type) {
            (1, 0) => {
                pool_type = read_varint(buf, &mut pos)?;
            }
            (2, 2) => {
                let sub = read_length_delimited(buf, &mut pos)?;
                gxu_rows.push(decode_gxu_pool(sub)?);
            }
            (3, 2) => {
                let sub = read_length_delimited(buf, &mut pos)?;
                credits = Some(decode_overage_credit_pool(sub)?);
            }
            _ => skip_wire_value(buf, &mut pos, wire_type)?,
        }
    }

    Ok((pool_type, gxu_rows, credits))
}

fn is_weekly_window_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.contains("week")
        || lower.contains("7-day")
        || lower.contains("7d")
        || title.contains("周")
        || title.contains("7 天")
        || title.contains("7天")
}

fn is_five_hour_window_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.contains("hour")
        || lower.contains("5h")
        || lower.contains("current")
        || title.contains("小时")
        || title.contains("当前")
        || title.contains("目前")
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

/// 解码 `GetUserStatusResponse` 中的真实订阅等级（`field 21 = user_subscription_tier`）。
pub fn decode_get_user_status_tier(
    buf: &[u8],
) -> anyhow::Result<Option<(&'static str, &'static str)>> {
    let mut pos = 0usize;
    let mut tier_opt = None;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field_num = tag >> 3;
        let wire_type = (tag & 0x07) as u32;
        if field_num == 21 && wire_type == 0 {
            let val = read_varint(buf, &mut pos)?;
            tier_opt = map_user_status_subscription_tier(val);
        } else {
            skip_wire_value(buf, &mut pos, wire_type)?;
        }
    }
    Ok(tier_opt)
}

/// 解码 `Assistant_Mobile_Robin_Quota_GetUsageInfoResponse` 二进制 Protobuf 负载。
pub fn decode_get_usage_info_response(buf: &[u8]) -> anyhow::Result<GeminiQuotaSnapshot> {
    let mut pos = 0usize;
    let mut tier_enum = 0u64;
    let mut five_hour: Option<GeminiGxuWindow> = None;
    let mut weekly: Option<GeminiGxuWindow> = None;
    let mut overage_credits = None;
    let mut summary_description = None;
    let mut unclassified_rows: Vec<GeminiGxuWindow> = Vec::new();

    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field_num = tag >> 3;
        let wire_type = (tag & 0x07) as u32;
        match (field_num, wire_type) {
            (2, 0) => {
                tier_enum = read_varint(buf, &mut pos)?;
            }
            (3, 2) => {
                let sub = read_length_delimited(buf, &mut pos)?;
                let (pool_type, gxu_rows, credits) = decode_usage_group(sub)?;
                if let Some(c) = credits {
                    overage_credits = Some(c);
                }
                if gxu_rows.len() == 1 {
                    let row = gxu_rows.into_iter().next().unwrap();
                    match pool_type {
                        1 => five_hour = Some(row),
                        2 => weekly = Some(row),
                        3 => {}
                        _ if is_weekly_window_title(&row.title) => weekly = Some(row),
                        _ if is_five_hour_window_title(&row.title) => five_hour = Some(row),
                        _ => unclassified_rows.push(row),
                    }
                } else {
                    for row in gxu_rows {
                        if is_weekly_window_title(&row.title) {
                            weekly = Some(row);
                        } else if is_five_hour_window_title(&row.title) {
                            five_hour = Some(row);
                        } else {
                            unclassified_rows.push(row);
                        }
                    }
                }
            }
            (4, 2) => {
                let sub = read_length_delimited(buf, &mut pos)?;
                summary_description = decode_usage_info_body_description(sub)?;
            }
            _ => skip_wire_value(buf, &mut pos, wire_type)?,
        }
    }

    for row in unclassified_rows {
        if five_hour.is_none() {
            five_hour = Some(row);
        } else if weekly.is_none() {
            weekly = Some(row);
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
