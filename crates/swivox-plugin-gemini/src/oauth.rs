//! `/Applications/Gemini.app`（`com.google.GeminiMacOS`）原生 Google OAuth 2.0 Loopback PKCE (`S256`) 认证实现。
//!
//! 严格对齐 `Gemini.app` 内置 `JANOAuthConfigHelper` 与 `argo::auth::AuthCodeProviderLocalhost`：
//! - 原生桌面 Client ID：`839509190550-l232s7lupkp6f57818eshd7u4sl4920h.apps.googleusercontent.com`
//!   + 运行时动态从本机安装的 `Gemini.app/Contents/MacOS/Gemini` 数据段提取配对 OAuth 客户端参数（支持环境变量覆盖与 `0600` 指纹缓存，零硬编码凭据）
//! - 完整 18 项原生权限域（包含 `auth/gemini`、`auth/assistant`、`auth/aicode`、`auth/cloud-platform` 等），
//!   产出的 `refresh_token` 同时支持：
//!   1. `robinfrontend-pa.googleapis.com` 原生 `RobinService/GetUsageInfo` 独立额度查询；
//!   2. `/Applications/Gemini.app/Contents/MacOS/Gemini --refresh_token=<token>` 原生账号切换；
//!   3. 内置 Code Mode（`Contents/Helpers/agy`）工作流。

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{Context, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use reqwest::Client;
use serde::{Deserialize, Serialize};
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
/// `Gemini.app` PROD（`enable_fst = true`）浏览器登录阶段唯一请求的 FST（Flexible Scope Token）根作用域：
/// 拿到 FST `refresh_token` 后，既可在 `refresh_token` 换取阶段按需下发 18 项 API 作用域与 `id_token`，
/// 又能通过 `https://accounts.google.com/webcredential/scopedCredentialExchange` 正常换取 WebView Cookie（避免 HTTP 400）。
pub const GEMINI_MACOS_FST_SCOPE: &str = "https://www.googleapis.com/auth/flexible-api";

const GOOGLE_AUTH_ENDPOINT: &str = "https://accounts.google.com/o/oauth2/auth";
const GOOGLE_TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";

thread_local! {
    static TEST_TOKEN_ENDPOINT: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
    static TEST_GEMINI_APP_PATH: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
pub fn set_google_token_endpoint_for_tests(url: Option<String>) -> Option<String> {
    TEST_TOKEN_ENDPOINT.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), url))
}

#[doc(hidden)]
pub fn set_gemini_app_path_for_tests(
    path: Option<std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    TEST_GEMINI_APP_PATH.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

fn effective_token_endpoint() -> String {
    TEST_TOKEN_ENDPOINT
        .with(|slot| slot.borrow().clone())
        .unwrap_or_else(|| GOOGLE_TOKEN_ENDPOINT.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiMacOsOAuthClient {
    pub client_id: String,
    pub client_secret: String,
    pub source_fingerprint: String,
}

static GEMINI_OAUTH_CLIENT_MEM_CACHE: OnceLock<Mutex<Option<GeminiMacOsOAuthClient>>> =
    OnceLock::new();

fn oauth_client_mem_slot() -> &'static Mutex<Option<GeminiMacOsOAuthClient>> {
    GEMINI_OAUTH_CLIENT_MEM_CACHE.get_or_init(|| Mutex::new(None))
}

fn oauth_client_cache_path() -> PathBuf {
    if let Some(data_dir) = crate::accounts::current_runtime_data_dir() {
        return data_dir.join("oauth-client-cache.json");
    }
    swivox_core::paths::default_plugin_data_dir("gemini").join("oauth-client-cache.json")
}

fn file_fingerprint(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    Some(format!("{}:{mtime}", meta.len()))
}

fn is_base64url_secret_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

/// 在给定字节区间内扫描 `GOCSPX-`（明文 `xor_key == 0` 或单字节 XOR 混淆的 35 字节客户端密钥）。
/// 优先匹配前缀 `-16` 处带有 Swift `ContiguousArray` 静态元素计数 `35u64` 的条目。
fn scan_buffer_for_gocspx_secret(buf: &[u8]) -> Option<String> {
    const SECRET_LEN: usize = 35;
    if buf.len() < SECRET_LEN {
        return None;
    }
    let mut fallback: Option<String> = None;
    let limit = buf.len() - SECRET_LEN;
    for i in 0..=limit {
        let key = buf[i] ^ b'G';
        if (buf[i + 1] ^ key) != b'O'
            || (buf[i + 2] ^ key) != b'C'
            || (buf[i + 3] ^ key) != b'S'
            || (buf[i + 4] ^ key) != b'P'
            || (buf[i + 5] ^ key) != b'X'
            || (buf[i + 6] ^ key) != b'-'
        {
            continue;
        }
        if !buf[i + 7..i + SECRET_LEN]
            .iter()
            .all(|&c| is_base64url_secret_char(c ^ key))
        {
            continue;
        }
        let decoded: Vec<u8> = buf[i..i + SECRET_LEN].iter().map(|&c| c ^ key).collect();
        let Ok(secret) = String::from_utf8(decoded) else {
            continue;
        };
        let has_swift_array_len = i >= 16
            && u64::from_le_bytes(buf[i - 16..i - 8].try_into().unwrap_or([0; 8]))
                == SECRET_LEN as u64;
        if has_swift_array_len {
            return Some(secret);
        }
        if fallback.is_none() {
            fallback = Some(secret);
        }
    }
    fallback
}

/// 解析 64 位 Mach-O（或 Universal Fat 二进制）的 `__DATA_CONST` / `__DATA` 数据段区间；
/// 若非 Mach-O（如单元测试合成文件），返回空切片列表以回退到小文件全量扫描。
fn parse_macho_data_segment_ranges(file: &mut std::fs::File, file_len: u64) -> Vec<(u64, u64)> {
    let mut head4 = [0u8; 4];
    if file.seek(SeekFrom::Start(0)).is_err() || file.read_exact(&mut head4).is_err() {
        return Vec::new();
    }
    let magic_be = u32::from_be_bytes(head4);
    let mut slice_offset = 0u64;
    if magic_be == 0xCAFE_BABE {
        let mut nfat_buf = [0u8; 4];
        if file.read_exact(&mut nfat_buf).is_err() {
            return Vec::new();
        }
        let nfat = u32::from_be_bytes(nfat_buf).min(16);
        let native_cpu: u32 = if cfg!(target_arch = "aarch64") {
            0x0100_000C
        } else {
            0x0100_0007
        };
        let mut chosen = None;
        for _ in 0..nfat {
            let mut arch = [0u8; 20];
            if file.read_exact(&mut arch).is_err() {
                break;
            }
            let cputype = u32::from_be_bytes([arch[0], arch[1], arch[2], arch[3]]);
            let off = u32::from_be_bytes([arch[8], arch[9], arch[10], arch[11]]) as u64;
            if cputype == native_cpu || chosen.is_none() {
                chosen = Some(off);
                if cputype == native_cpu {
                    break;
                }
            }
        }
        if let Some(off) = chosen {
            slice_offset = off;
        }
    }

    let mut hdr = [0u8; 32];
    if file.seek(SeekFrom::Start(slice_offset)).is_err() || file.read_exact(&mut hdr).is_err() {
        return Vec::new();
    }
    let magic_le = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    if magic_le != 0xFEED_FACF {
        return Vec::new();
    }
    let ncmds = u32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]).min(512);
    let sizeofcmds = u32::from_le_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]) as usize;
    if sizeofcmds == 0 || sizeofcmds > 256 * 1024 {
        return Vec::new();
    }
    let mut cmds = vec![0u8; sizeofcmds];
    if file.read_exact(&mut cmds).is_err() {
        return Vec::new();
    }

    let mut ranges = Vec::new();
    let mut pos = 0usize;
    for _ in 0..ncmds {
        if pos + 8 > cmds.len() {
            break;
        }
        let cmd = u32::from_le_bytes([cmds[pos], cmds[pos + 1], cmds[pos + 2], cmds[pos + 3]]);
        let cmdsize =
            u32::from_le_bytes([cmds[pos + 4], cmds[pos + 5], cmds[pos + 6], cmds[pos + 7]])
                as usize;
        if cmdsize < 8 || pos + cmdsize > cmds.len() {
            break;
        }
        if cmd == 0x19 && cmdsize >= 72 {
            let seg_raw = &cmds[pos + 8..pos + 24];
            let seg_name = seg_raw
                .split(|&b| b == 0)
                .next()
                .and_then(|s| std::str::from_utf8(s).ok())
                .unwrap_or("");
            if matches!(seg_name, "__DATA_CONST" | "__DATA") {
                let fileoff =
                    u64::from_le_bytes(cmds[pos + 40..pos + 48].try_into().unwrap_or([0; 8]));
                let filesize =
                    u64::from_le_bytes(cmds[pos + 48..pos + 56].try_into().unwrap_or([0; 8]));
                let abs_start = slice_offset.saturating_add(fileoff);
                let abs_end = abs_start.saturating_add(filesize).min(file_len);
                if abs_end > abs_start && (abs_end - abs_start) <= 64 * 1024 * 1024 {
                    ranges.push((abs_start, abs_end - abs_start));
                }
            }
        }
        pos += cmdsize;
    }
    ranges
}

fn extract_gocspx_secret_from_executable(exe_path: &Path) -> anyhow::Result<String> {
    let mut file = std::fs::File::open(exe_path)
        .with_context(|| format!("打开 Gemini.app 可执行文件失败: {}", exe_path.display()))?;
    let file_len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let data_ranges = parse_macho_data_segment_ranges(&mut file, file_len);

    if !data_ranges.is_empty() {
        for (offset, len) in data_ranges {
            if file.seek(SeekFrom::Start(offset)).is_err() {
                continue;
            }
            let mut buf = vec![0u8; len as usize];
            if file.read_exact(&mut buf).is_ok()
                && let Some(secret) = scan_buffer_for_gocspx_secret(&buf)
            {
                return Ok(secret);
            }
        }
    } else if file_len <= 32 * 1024 * 1024 {
        file.seek(SeekFrom::Start(0))?;
        let mut buf = Vec::with_capacity(file_len as usize);
        file.read_to_end(&mut buf)?;
        if let Some(secret) = scan_buffer_for_gocspx_secret(&buf) {
            return Ok(secret);
        }
    }

    bail!(
        "未能从 {} 提取 Gemini.app OAuth 客户端参数，请确认已安装官方 Gemini.app 客户端或配置环境变量 SWIVOX_GEMINI_OAUTH_CLIENT_SECRET。",
        exe_path.display()
    )
}

fn candidate_gemini_executables(custom_app_path: Option<&str>) -> Vec<PathBuf> {
    let mut bundles = Vec::new();
    if let Some(custom) = custom_app_path.map(str::trim).filter(|s| !s.is_empty()) {
        bundles.push(PathBuf::from(custom));
    }
    bundles.push(PathBuf::from("/Applications/Gemini.app"));
    if let Some(base) = directories::BaseDirs::new() {
        bundles.push(base.home_dir().join("Applications/Gemini.app"));
    }
    let mut exes = Vec::new();
    for b in bundles {
        if b.is_file() {
            exes.push(b);
        } else {
            let exe = b.join("Contents/MacOS/Gemini");
            if exe.is_file() {
                exes.push(exe);
            }
        }
    }
    exes
}

/// 动态解析本机 `Gemini.app` 的原生 Google OAuth 客户端参数（带内存 + `0600` 指纹文件缓存）。
pub fn resolve_gemini_macos_oauth_client(
    custom_app_path: Option<&str>,
) -> anyhow::Result<GeminiMacOsOAuthClient> {
    if let Some(test_app) = TEST_GEMINI_APP_PATH.with(|slot| slot.borrow().clone()) {
        let exe = if test_app.is_file() {
            test_app
        } else {
            test_app.join("Contents/MacOS/Gemini")
        };
        let secret = extract_gocspx_secret_from_executable(&exe)?;
        return Ok(GeminiMacOsOAuthClient {
            client_id: GEMINI_MACOS_OAUTH_CLIENT_ID.to_string(),
            client_secret: secret,
            source_fingerprint: "test".to_string(),
        });
    }

    if let Ok(env_secret) = std::env::var("SWIVOX_GEMINI_OAUTH_CLIENT_SECRET") {
        let sec = env_secret.trim().to_string();
        if !sec.is_empty() {
            let cid = std::env::var("SWIVOX_GEMINI_OAUTH_CLIENT_ID")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| GEMINI_MACOS_OAUTH_CLIENT_ID.to_string());
            return Ok(GeminiMacOsOAuthClient {
                client_id: cid,
                client_secret: sec,
                source_fingerprint: "env".to_string(),
            });
        }
    }

    let state_custom = if custom_app_path.is_none() {
        let p = crate::accounts::load_gemini_state().custom_app_path;
        (!p.trim().is_empty()).then_some(p)
    } else {
        None
    };
    let effective_custom = custom_app_path.or(state_custom.as_deref());

    let cache_path = oauth_client_cache_path();
    let disk_cached: Option<GeminiMacOsOAuthClient> = std::fs::read_to_string(&cache_path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok());

    if let Some(exe_path) = candidate_gemini_executables(effective_custom)
        .into_iter()
        .find(|p| p.is_file())
    {
        let fp = file_fingerprint(&exe_path).unwrap_or_default();
        if let Ok(guard) = oauth_client_mem_slot().lock()
            && let Some(ref mem) = *guard
            && !fp.is_empty()
            && mem.source_fingerprint == fp
        {
            return Ok(mem.clone());
        }
        if let Some(ref cached) = disk_cached
            && !fp.is_empty()
            && cached.source_fingerprint == fp
            && !cached.client_id.is_empty()
            && !cached.client_secret.is_empty()
        {
            if let Ok(mut guard) = oauth_client_mem_slot().lock() {
                *guard = Some(cached.clone());
            }
            return Ok(cached.clone());
        }

        let secret = extract_gocspx_secret_from_executable(&exe_path)?;
        let extracted = GeminiMacOsOAuthClient {
            client_id: GEMINI_MACOS_OAUTH_CLIENT_ID.to_string(),
            client_secret: secret,
            source_fingerprint: fp,
        };
        if let Ok(json_bytes) = serde_json::to_vec_pretty(&extracted) {
            let _ = swivox_core::settings::atomic_write(&cache_path, &json_bytes);
        }
        if let Ok(mut guard) = oauth_client_mem_slot().lock() {
            *guard = Some(extracted.clone());
        }
        return Ok(extracted);
    }

    if let Some(cached) = disk_cached
        && !cached.client_id.is_empty()
        && !cached.client_secret.is_empty()
    {
        return Ok(cached);
    }

    bail!(
        "未检测到本机安装的 /Applications/Gemini.app 客户端，请先安装 Gemini.app（或在「Gemini 增强」中指定自定义路径）后再发起原生 Google OAuth 登录。"
    )
}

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

    let oauth_client = resolve_gemini_macos_oauth_client(None)?;
    let mut auth_url = Url::parse(GOOGLE_AUTH_ENDPOINT).context("解析 Google OAuth 地址失败")?;
    {
        let mut pairs = auth_url.query_pairs_mut();
        pairs
            .append_pair("client_id", &oauth_client.client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", GEMINI_MACOS_FST_SCOPE)
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent")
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
    #[serde(default)]
    scope: Option<String>,
}

async fn exchange_gemini_authorization_code(
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
    proxy_url: Option<&str>,
) -> anyhow::Result<NativeGeminiExchangedTokens> {
    let oauth_client = resolve_gemini_macos_oauth_client(None)?;
    let http = build_gemini_http_client(proxy_url, 25)?;
    let form = [
        ("code", code),
        ("client_id", oauth_client.client_id.as_str()),
        ("client_secret", oauth_client.client_secret.as_str()),
        ("code_verifier", code_verifier),
        ("redirect_uri", redirect_uri),
        ("grant_type", "authorization_code"),
    ];

    let resp = http
        .post(effective_token_endpoint())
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
    let initial_expiry = now + parsed.expires_in.unwrap_or(3600);

    // 对齐 Gemini.app `oauth_credential.cc`：当授权码换回的是 FST (`flexible-api`) 凭据（缺少 userinfo/id_token）时，
    // 立即使用该 FST `refresh_token` 下发完整的 18 项原生 API 作用域 access_token + id_token。
    let returned_scope = parsed.scope.as_deref().unwrap_or("");
    let is_fst_only_response = returned_scope.contains("flexible-api")
        && !returned_scope.contains("userinfo.email");
    if is_fst_only_response || parsed.id_token.is_none() {
        match refresh_native_gemini_access_token(&refresh_token, proxy_url).await {
            Ok(downscoped) => {
                return Ok(NativeGeminiExchangedTokens {
                    access_token: downscoped.access_token,
                    refresh_token: if downscoped.refresh_token.trim().is_empty() {
                        refresh_token
                    } else {
                        downscoped.refresh_token
                    },
                    expiry_timestamp: downscoped.expiry_timestamp,
                    id_token: downscoped.id_token.or(parsed.id_token),
                });
            }
            Err(err) if is_fst_only_response => {
                return Err(err.context("使用 FST refresh_token 下发 Gemini API 作用域访问令牌失败"));
            }
            Err(_) => {}
        }
    }

    Ok(NativeGeminiExchangedTokens {
        access_token: parsed.access_token,
        refresh_token,
        expiry_timestamp: initial_expiry,
        id_token: parsed.id_token,
    })
}

/// 使用 `Gemini.app` 原生 PKCE Client ID 刷新 `refresh_token`（对齐 `oauth_credential.cc` 附带 18 项 API `scope` 以兼容 FST 凭据；
/// 若遇到旧版非 FST 子集凭据返回 `invalid_scope`，自动回退无 `scope` 参数重试一次）。
pub async fn refresh_native_gemini_access_token(
    refresh_token: &str,
    proxy_url: Option<&str>,
) -> anyhow::Result<NativeGeminiExchangedTokens> {
    let trimmed = refresh_token.trim();
    if trimmed.is_empty() {
        bail!("refresh_token 不能为空");
    }
    let oauth_client = resolve_gemini_macos_oauth_client(None)?;
    let http = build_gemini_http_client(proxy_url, 20)?;
    let scope_joined = GEMINI_MACOS_OAUTH_SCOPES.join(" ");
    let form_with_scope = [
        ("client_id", oauth_client.client_id.as_str()),
        ("client_secret", oauth_client.client_secret.as_str()),
        ("refresh_token", trimmed),
        ("grant_type", "refresh_token"),
        ("scope", scope_joined.as_str()),
    ];

    let resp = http
        .post(effective_token_endpoint())
        .form(&form_with_scope)
        .send()
        .await
        .context("刷新 Gemini Google Access Token 网络请求失败")?;
    let mut status = resp.status();
    let mut body_text = resp.text().await.unwrap_or_default();

    if status == reqwest::StatusCode::BAD_REQUEST && body_text.contains("invalid_scope") {
        let form_legacy = [
            ("client_id", oauth_client.client_id.as_str()),
            ("client_secret", oauth_client.client_secret.as_str()),
            ("refresh_token", trimmed),
            ("grant_type", "refresh_token"),
        ];
        let retry = http
            .post(effective_token_endpoint())
            .form(&form_legacy)
            .send()
            .await
            .context("刷新 Gemini Google Access Token（兼容回退）网络请求失败")?;
        status = retry.status();
        body_text = retry.text().await.unwrap_or_default();
    }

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

    let tokens =
        exchange_gemini_authorization_code(&code, &redirect_uri, &code_verifier, proxy_url).await?;
    let user = fetch_google_userinfo(&tokens.access_token, proxy_url).await?;
    cancel_native_gemini_oauth();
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

    let tokens =
        exchange_gemini_authorization_code(&code, &redirect_uri, &code_verifier, proxy_url).await?;
    let user = fetch_google_userinfo(&tokens.access_token, proxy_url).await?;
    cancel_native_gemini_oauth();
    Ok((tokens, user))
}
