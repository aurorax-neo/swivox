//! `/Applications/Gemini.app`（`com.google.GeminiMacOS`）原生 Google OAuth 2.0 Loopback PKCE (`S256`) 认证实现。
//!
//! 严格对齐 `Gemini.app` 内置 `JANOAuthConfigHelper` 与 `argo::auth::AuthCodeProviderLocalhost`：
//! - 原生桌面 PKCE Client ID：`839509190550-l232s7lupkp6f57818eshd7u4sl4920h.apps.googleusercontent.com`（无 `client_secret`）
//! - 完整 18 项原生权限域（包含 `auth/gemini`、`auth/assistant`、`auth/aicode`、`auth/cloud-platform` 等），
//!   产出的 `refresh_token` 同时支持：
//!   1. `robinfrontend-pa.googleapis.com` 原生 `RobinService/GetUsageInfo` 独立额度查询；
//!   2. `/Applications/Gemini.app/Contents/MacOS/Gemini --refresh_token=<token>` 原生账号切换；
//!   3. 内置 Code Mode（`Contents/Helpers/agy`）工作流。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use reqwest::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use swivox_core::antigravity::AntigravityOAuthStartResponse;
use swivox_core::antigravity::oauth::{GoogleUserInfo, fetch_google_userinfo};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use url::Url;
use uuid::Uuid;

pub const GEMINI_MACOS_CLIENT_KEY: &str = "gemini_macos";
pub const GEMINI_MACOS_OAUTH_CLIENT_ID: &str =
    "839509190550-l232s7lupkp6f57818eshd7u4sl4920h.apps.googleusercontent.com";

const GOOGLE_AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const GOOGLE_TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";

pub const GEMINI_MACOS_OAUTH_SCOPES: &[&str] = &[
    "openid",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
    "https://www.googleapis.com/auth/assistant",
    "https://www.googleapis.com/auth/client_channel",
    "https://www.googleapis.com/auth/gemini",
    "https://www.googleapis.com/auth/calendar",
    "https://www.googleapis.com/auth/drive",
    "https://www.googleapis.com/auth/photos.image.readonly",
    "https://www.googleapis.com/auth/photospicker.mediaitems.readonly",
    "https://www.googleapis.com/auth/oauth_integrations",
    "https://www.googleapis.com/auth/experimentsandconfigs",
    "https://www.googleapis.com/auth/cclog",
    "https://www.googleapis.com/auth/supportcontent",
    "https://www.googleapis.com/auth/mobile_user_preferences",
    "https://www.googleapis.com/auth/notifications",
    "https://www.googleapis.com/auth/cloud-platform",
    "https://www.googleapis.com/auth/aicode",
];

#[derive(Debug, Clone)]
pub struct NativeGeminiExchangedTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expiry_timestamp: i64,
    pub id_token: Option<String>,
}

struct PendingGeminiOAuthSession {
    login_id: String,
    state_token: String,
    code_verifier: String,
    redirect_uri: String,
    code_rx: Option<oneshot::Receiver<Result<String, String>>>,
    cancel_tx: Option<oneshot::Sender<()>>,
}

static PENDING_GEMINI_OAUTH: OnceLock<Mutex<Option<PendingGeminiOAuthSession>>> = OnceLock::new();

fn pending_slot() -> &'static Mutex<Option<PendingGeminiOAuthSession>> {
    PENDING_GEMINI_OAUTH.get_or_init(|| Mutex::new(None))
}

pub fn build_gemini_http_client(
    proxy_url: Option<&str>,
    timeout_secs: u64,
) -> anyhow::Result<Client> {
    let effective_spec = match proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => Some(s.to_string()),
        None => swivox_core::network_proxies::resolve_client_proxy_spec("gemini_app"),
    };
    let builder = Client::builder().timeout(Duration::from_secs(timeout_secs));
    let builder = match effective_spec.as_deref() {
        Some(spec) if spec.eq_ignore_ascii_case("direct") => builder.no_proxy(),
        Some(spec) => {
            let proxy = reqwest::Proxy::all(spec)
                .with_context(|| format!("Gemini 代理配置无效: {spec}"))?
                .no_proxy(reqwest::NoProxy::from_string("localhost,127.0.0.1,::1"));
            builder.proxy(proxy)
        }
        None => builder,
    };
    builder.build().context("初始化 Gemini HTTP 客户端失败")
}

fn generate_pkce_verifier_and_challenge() -> (String, String) {
    let mut raw = [0u8; 48];
    raw[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    raw[16..32].copy_from_slice(Uuid::new_v4().as_bytes());
    raw[32..48].copy_from_slice(Uuid::new_v4().as_bytes());
    let verifier = URL_SAFE_NO_PAD.encode(raw);
    let digest = Sha256::digest(verifier.as_bytes());
    let challenge = URL_SAFE_NO_PAD.encode(digest);
    (verifier, challenge)
}

pub fn cancel_native_gemini_oauth() {
    if let Ok(mut guard) = pending_slot().lock()
        && let Some(mut prev) = guard.take()
        && let Some(tx) = prev.cancel_tx.take()
    {
        let _ = tx.send(());
    }
}

/// 启动 `Gemini.app` 原生本地回环 PKCE (`S256`) 登录会话。
pub async fn start_native_gemini_oauth_with_hint(
    login_hint: Option<&str>,
) -> anyhow::Result<AntigravityOAuthStartResponse> {
    cancel_native_gemini_oauth();

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .context("绑定本地 Gemini OAuth 回调监听端口失败")?;
    let port = listener
        .local_addr()
        .context("读取本地 Gemini OAuth 监听端口失败")?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{port}");
    let login_id = Uuid::new_v4().to_string();
    let state_token = Uuid::new_v4().simple().to_string();
    let (code_verifier, code_challenge) = generate_pkce_verifier_and_challenge();

    let scope_joined = GEMINI_MACOS_OAUTH_SCOPES.join(" ");
    let mut auth_url = Url::parse(GOOGLE_AUTH_ENDPOINT).context("解析 Google OAuth 地址失败")?;
    {
        let mut pairs = auth_url.query_pairs_mut();
        pairs
            .append_pair("client_id", GEMINI_MACOS_OAUTH_CLIENT_ID)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", &scope_joined)
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent")
            .append_pair("include_granted_scopes", "true")
            .append_pair("state", &state_token)
            .append_pair("code_challenge", &code_challenge)
            .append_pair("code_challenge_method", "S256");
        if let Some(hint) = login_hint.map(str::trim).filter(|s| !s.is_empty()) {
            pairs.append_pair("login_hint", hint);
        }
    }

    let (code_tx, code_rx) = oneshot::channel::<Result<String, String>>();
    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
    let expected_state = state_token.clone();

    tokio::spawn(async move {
        let _ = run_loopback_callback_server(listener, expected_state, code_tx, cancel_rx).await;
    });

    let verification_uri = auth_url.to_string();
    if let Ok(mut guard) = pending_slot().lock() {
        *guard = Some(PendingGeminiOAuthSession {
            login_id: login_id.clone(),
            state_token,
            code_verifier,
            redirect_uri: redirect_uri.clone(),
            code_rx: Some(code_rx),
            cancel_tx: Some(cancel_tx),
        });
    }

    Ok(AntigravityOAuthStartResponse {
        login_id,
        verification_uri,
        callback_url: redirect_uri,
        client_key: GEMINI_MACOS_CLIENT_KEY.to_string(),
    })
}

async fn run_loopback_callback_server(
    listener: TcpListener,
    expected_state: String,
    code_tx: oneshot::Sender<Result<String, String>>,
    mut cancel_rx: oneshot::Receiver<()>,
) -> anyhow::Result<()> {
    let timeout = tokio::time::sleep(Duration::from_secs(300));
    tokio::pin!(timeout);

    loop {
        let stream_res = tokio::select! {
            _ = &mut cancel_rx => return Ok(()),
            _ = &mut timeout => {
                let _ = code_tx.send(Err("等待浏览器 Google OAuth 回调超时（5 分钟）".to_string()));
                return Ok(());
            }
            accepted = listener.accept() => accepted,
        };

        let Ok((mut socket, _)) = stream_res else {
            continue;
        };

        let mut buf = vec![0u8; 8192];
        let n = match tokio::time::timeout(Duration::from_secs(5), socket.read(&mut buf)).await {
            Ok(Ok(n)) if n > 0 => n,
            _ => continue,
        };
        let req_str = String::from_utf8_lossy(&buf[..n]);
        let first_line = req_str.lines().next().unwrap_or("");
        let path_part = first_line.split_whitespace().nth(1).unwrap_or("/");
        if path_part.starts_with("/favicon") {
            let _ = socket
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await;
            continue;
        }

        let full_url = format!("http://127.0.0.1{path_part}");
        let Ok(parsed) = Url::parse(&full_url) else {
            continue;
        };
        let query: HashMap<String, String> = parsed.query_pairs().into_owned().collect();

        if let Some(err) = query.get("error") {
            let html = build_callback_html(
                false,
                &format!("Google 授权未完成：{err}。请返回 Swivox 重试。"),
            );
            let _ = write_http_html(&mut socket, 400, &html).await;
            let _ = code_tx.send(Err(format!("Google OAuth 返回错误: {err}")));
            return Ok(());
        }

        let Some(code) = query.get("code").filter(|c| !c.trim().is_empty()) else {
            let _ = write_http_html(
                &mut socket,
                400,
                &build_callback_html(false, "未检测到授权码 code 参数。"),
            )
            .await;
            continue;
        };

        if query.get("state").map(String::as_str) != Some(expected_state.as_str()) {
            let _ = write_http_html(
                &mut socket,
                400,
                &build_callback_html(false, "OAuth state 校验不匹配，已拒绝本次回调。"),
            )
            .await;
            let _ = code_tx.send(Err("OAuth state 校验失败".to_string()));
            return Ok(());
        }

        let html = build_callback_html(
            true,
            "Gemini.app 原生 Google 账号授权成功！现在可以关闭此标签页返回 Swivox。",
        );
        let _ = write_http_html(&mut socket, 200, &html).await;
        let _ = code_tx.send(Ok(code.clone()));
        return Ok(());
    }
}

async fn write_http_html(
    socket: &mut tokio::net::TcpStream,
    status: u16,
    body: &str,
) -> anyhow::Result<()> {
    let reason = if status == 200 { "OK" } else { "Bad Request" };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(resp.as_bytes()).await?;
    let _ = socket.shutdown().await;
    Ok(())
}

fn build_callback_html(ok: bool, msg: &str) -> String {
    let accent = if ok { "#3b82f6" } else { "#ef4444" };
    let title = if ok {
        "Swivox · Gemini 授权完成"
    } else {
        "Swivox · Gemini 授权失败"
    };
    format!(
        r#"<!DOCTYPE html><html lang="zh-CN"><head><meta charset="utf-8"><title>{title}</title>
<style>body{{margin:0;min-height:100vh;display:flex;align-items:center;justify-content:center;background:#0b1120;color:#e5e7eb;font-family:-apple-system,BlinkMacSystemFont,"PingFang SC",sans-serif}}
.card{{max-width:440px;padding:32px;border-radius:16px;background:#111827;border:1px solid #1f2937;box-shadow:0 20px 50px rgba(0,0,0,.45);text-align:center}}
.dot{{width:12px;height:12px;border-radius:999px;background:{accent};display:inline-block;margin-right:8px}}
h1{{font-size:18px;margin:0 0 12px;display:flex;align-items:center;justify-content:center}}
p{{font-size:14px;line-height:1.6;color:#9ca3af;margin:0}}</style></head>
<body><div class="card"><h1><span class="dot"></span>{title}</h1><p>{msg}</p></div></body></html>"#
    )
}

#[derive(Debug, Deserialize)]
struct GoogleTokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
    #[serde(default)]
    id_token: Option<String>,
}

async fn exchange_gemini_authorization_code(
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
    proxy_url: Option<&str>,
) -> anyhow::Result<NativeGeminiExchangedTokens> {
    let http = build_gemini_http_client(proxy_url, 25)?;
    let form = [
        ("code", code),
        ("client_id", GEMINI_MACOS_OAUTH_CLIENT_ID),
        ("code_verifier", code_verifier),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
    ];

    let resp = http
        .post(GOOGLE_TOKEN_ENDPOINT)
        .form(&form)
        .send()
        .await
        .context("请求 Google OAuth Token 交换端点失败（请检查 Gemini 代理配置）")?;
    let status = resp.status();
    let body_text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!("Gemini OAuth Token 交换失败 (HTTP {status}): {body_text}");
    }
    let parsed: GoogleTokenResponse =
        serde_json::from_str(&body_text).context("解析 Google OAuth Token 响应 JSON 失败")?;
    let refresh_token = parsed
        .refresh_token
        .filter(|s| !s.trim().is_empty())
        .context("Google OAuth 响应未返回 refresh_token，请重试并在同意页确认授权")?;
    let now = Utc::now().timestamp();
    let expiry_timestamp = now + parsed.expires_in.unwrap_or(3600);

    Ok(NativeGeminiExchangedTokens {
        access_token: parsed.access_token,
        refresh_token,
        expiry_timestamp,
        id_token: parsed.id_token,
    })
}

/// 使用 `Gemini.app` 原生 PKCE Client ID 刷新 `refresh_token`。
pub async fn refresh_native_gemini_access_token(
    refresh_token: &str,
    proxy_url: Option<&str>,
) -> anyhow::Result<NativeGeminiExchangedTokens> {
    let trimmed = refresh_token.trim();
    if trimmed.is_empty() {
        bail!("refresh_token 不能为空");
    }
    let http = build_gemini_http_client(proxy_url, 20)?;
    let form = [
        ("client_id", GEMINI_MACOS_OAUTH_CLIENT_ID),
        ("refresh_token", trimmed),
        ("grant_type", "refresh_token"),
    ];

    let resp = http
        .post(GOOGLE_TOKEN_ENDPOINT)
        .form(&form)
        .send()
        .await
        .context("刷新 Gemini Google Access Token 网络请求失败")?;
    let status = resp.status();
    let body_text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        if body_text.contains("unauthorized_client") {
            bail!(
                "该 refresh_token 并非由 Gemini.app 原生客户端签发（例如来自 Antigravity 或其他 CLI），无法用于查询 Gemini 独立额度或切换 Gemini.app 账号。请点击「重新授权」完成 Gemini 原生浏览器登录。"
            );
        }
        bail!("刷新 Gemini Google Access Token 失败 (HTTP {status}): {body_text}");
    }
    let parsed: GoogleTokenResponse =
        serde_json::from_str(&body_text).context("解析刷新 Token 响应失败")?;
    let now = Utc::now().timestamp();
    Ok(NativeGeminiExchangedTokens {
        access_token: parsed.access_token,
        refresh_token: parsed
            .refresh_token
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| trimmed.to_string()),
        expiry_timestamp: now + parsed.expires_in.unwrap_or(3600),
        id_token: parsed.id_token,
    })
}

pub async fn wait_native_gemini_oauth_callback(
    login_id: &str,
    proxy_url: Option<&str>,
) -> anyhow::Result<(NativeGeminiExchangedTokens, GoogleUserInfo)> {
    let (code_rx, redirect_uri, code_verifier) = {
        let mut guard = pending_slot()
            .lock()
            .map_err(|_| anyhow::anyhow!("Gemini OAuth 会话锁异常"))?;
        let session = guard
            .as_mut()
            .context("当前没有正在进行的 Gemini OAuth 登录会话")?;
        if session.login_id != login_id {
            bail!("Gemini OAuth 登录会话已过期或已被新会话替换");
        }
        let rx = session
            .code_rx
            .take()
            .context("该 Gemini OAuth 会话已在等待回调中")?;
        (rx, session.redirect_uri.clone(), session.code_verifier.clone())
    };

    let code = match code_rx.await {
        Ok(Ok(code)) => code,
        Ok(Err(msg)) => {
            cancel_native_gemini_oauth();
            bail!("{msg}");
        }
        Err(_) => {
            cancel_native_gemini_oauth();
            bail!("Gemini OAuth 登录已取消");
        }
    };

    cancel_native_gemini_oauth();
    let tokens =
        exchange_gemini_authorization_code(&code, &redirect_uri, &code_verifier, proxy_url).await?;
    let user = fetch_google_userinfo(&tokens.access_token, proxy_url).await?;
    Ok((tokens, user))
}

pub async fn complete_native_gemini_manual_callback(
    callback_url_or_code: &str,
    proxy_url: Option<&str>,
) -> anyhow::Result<(NativeGeminiExchangedTokens, GoogleUserInfo)> {
    let raw = callback_url_or_code.trim();
    if raw.is_empty() {
        bail!("请输入浏览器跳转后的完整回调 URL 或 code");
    }

    let (expected_state, redirect_uri, code_verifier) = {
        let guard = pending_slot()
            .lock()
            .map_err(|_| anyhow::anyhow!("Gemini OAuth 会话锁异常"))?;
        let session = guard
            .as_ref()
            .context("当前没有待完成的 Gemini OAuth 登录会话，请先点击登录")?;
        (
            session.state_token.clone(),
            session.redirect_uri.clone(),
            session.code_verifier.clone(),
        )
    };

    let code = if raw.starts_with("http://") || raw.starts_with("https://") {
        let parsed = Url::parse(raw).context("解析手动粘贴的回调 URL 失败")?;
        let pairs: HashMap<String, String> = parsed.query_pairs().into_owned().collect();
        if let Some(err) = pairs.get("error") {
            bail!("回调 URL 中包含 Google OAuth 错误: {err}");
        }
        if let Some(st) = pairs.get("state")
            && st != &expected_state
        {
            bail!("回调 URL 的 state 与当前登录会话不匹配");
        }
        pairs
            .get("code")
            .cloned()
            .filter(|c| !c.trim().is_empty())
            .context("回调 URL 中未找到 code 参数")?
    } else {
        raw.to_string()
    };

    cancel_native_gemini_oauth();
    let tokens =
        exchange_gemini_authorization_code(&code, &redirect_uri, &code_verifier, proxy_url).await?;
    let user = fetch_google_userinfo(&tokens.access_token, proxy_url).await?;
    Ok((tokens, user))
}
