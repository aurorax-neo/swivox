//! 跨平台 `ProxyBridge` 免 TUN 按进程透明代理联动引擎。
//!
//! 背景与原理：
//! - 官方 `/Applications/Gemini.app`（`com.google.GeminiMacOS`）内部的 `ArgoLib`（`curl_api.cc:699`）
//!   硬编码执行 `curl_easy_setopt(handle, CURLOPT_NOPROXY, "*")`，显式忽略所有代理环境变量与系统代理；
//! - 本模块对接 MIT 开源、官方已签名公证的 `InterceptSuite/ProxyBridge` 透明代理引擎，在不开启全局 TUN
//!   虚拟网卡的前提下，仅按进程/Bundle ID 将 Gemini 客户端（含 OAuth 换取/续期与 gRPC 流量）精准路由到
//!   Swivox 当前账号对应的代理池节点：
//!   - **macOS**：借用上游已公证 `ProxyBridge.app` 的 `NETransparentProxyProvider`（`/usr/local/bin/proxybridge --profile -`），
//!     按 `com.google.GeminiMacOS; <Gemini.app>/*` 精准拦截，同时默认启用 `dnsEnabled + sendDomain` 防止 DNS 污染（不修改 `/etc/hosts`、不装 root 后台守护、不与 Clash/Surge 冲突）；
//!   - **Windows**：优先使用随 Gemini 插件包内置分发的 `runtime/proxybridge/ProxyBridge_CLI.exe`（附带 `ProxyBridgeCore.dll` + 微软 WHQL 签名 `WinDivert.dll`/`WinDivert64.sys`），免外部安装器即装即用；
//!   - **Linux**：优先使用随 Gemini 插件包内置分发的 `runtime/proxybridge/ProxyBridge`（自包含 eBPF 二进制），免外部安装器即装即用。

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::accounts::{
    current_runtime_plugin_dir, effective_gemini_accounts_path,
    is_gemini_plugin_dir_overridden_for_tests,
};
use crate::process::GEMINI_MACOS_BUNDLE_ID;

pub const PROXY_BRIDGE_RELEASES_URL: &str = "https://github.com/InterceptSuite/ProxyBridge/releases";
pub const PROXY_BRIDGE_RELEASES_API_URL: &str =
    "https://api.github.com/repos/InterceptSuite/ProxyBridge/releases?per_page=15";
pub const PROXY_BRIDGE_MACOS_BUNDLE_ID: &str = "com.interceptsuite.ProxyBridge";
pub const PROXY_BRIDGE_MACOS_APP_PATH: &str = "/Applications/ProxyBridge.app";
/// Windows / Linux 插件包内嵌 ProxyBridge 运行时相对目录（位于 `<plugin_dir>/runtime/proxybridge`）。
pub const BUNDLED_PROXY_BRIDGE_REL_DIR: &str = "runtime/proxybridge";
/// 内置 ProxyBridge 运行时版本与校验元数据文件。
pub const BUNDLED_PROXY_BRIDGE_META_FILE: &str = "proxybridge-runtime.json";
/// Windows 内置 ProxyBridge 运行时必需的同目录文件集合。
pub const BUNDLED_WINDOWS_REQUIRED_FILES: &[&str] = &[
    "ProxyBridge_CLI.exe",
    "ProxyBridgeCore.dll",
    "WinDivert.dll",
    "WinDivert64.sys",
];
const MAX_PROXY_BRIDGE_DOWNLOAD_BYTES: usize = 64 * 1024 * 1024;
const SWIVOX_PROFILE_NAME: &str = "swivox-gemini";
const SWIVOX_MACOS_PROXY_ID: &str = "swivox-gemini-proxy";

thread_local! {
    static TEST_BINARY_PATH: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    static TEST_BUNDLED_OVERRIDE: std::cell::RefCell<Option<bool>> = const { std::cell::RefCell::new(None) };
    static TEST_RUNTIME_DIR: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    static TEST_GUI_RUNNING_OVERRIDE: std::cell::RefCell<Option<bool>> = const { std::cell::RefCell::new(None) };
    static TEST_RELEASES_API_URL: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
pub fn set_proxy_bridge_binary_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_BINARY_PATH.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

#[doc(hidden)]
pub fn set_proxy_bridge_bundled_for_tests(val: Option<bool>) -> Option<bool> {
    TEST_BUNDLED_OVERRIDE.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), val))
}

#[doc(hidden)]
pub fn set_proxy_bridge_runtime_dir_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    TEST_RUNTIME_DIR.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), path))
}

#[doc(hidden)]
pub fn set_proxy_bridge_gui_running_for_tests(val: Option<bool>) -> Option<bool> {
    TEST_GUI_RUNNING_OVERRIDE.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), val))
}

#[doc(hidden)]
pub fn set_proxy_bridge_releases_api_url_for_tests(url: Option<String>) -> Option<String> {
    TEST_RELEASES_API_URL.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), url))
}

fn effective_releases_api_url() -> String {
    TEST_RELEASES_API_URL
        .with(|slot| slot.borrow().clone())
        .unwrap_or_else(|| PROXY_BRIDGE_RELEASES_API_URL.to_string())
}

fn runtime_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn lock_runtime() -> std::sync::MutexGuard<'static, ()> {
    runtime_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

enum ManagedBridgeChild {
    #[cfg(not(target_os = "macos"))]
    Std(std::process::Child),
    #[cfg(target_os = "macos")]
    Disclaimed(swivox_core::macos_spawn::DisclaimedChild),
}

impl ManagedBridgeChild {
    fn id(&self) -> u32 {
        match self {
            #[cfg(not(target_os = "macos"))]
            Self::Std(c) => c.id(),
            #[cfg(target_os = "macos")]
            Self::Disclaimed(c) => c.id(),
        }
    }

    fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        match self {
            #[cfg(not(target_os = "macos"))]
            Self::Std(c) => c.try_wait(),
            #[cfg(target_os = "macos")]
            Self::Disclaimed(c) => c.try_wait(),
        }
    }

    fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        match self {
            #[cfg(not(target_os = "macos"))]
            Self::Std(c) => c.wait(),
            #[cfg(target_os = "macos")]
            Self::Disclaimed(c) => c.wait(),
        }
    }

    fn write_stdin_and_close(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match self {
            #[cfg(not(target_os = "macos"))]
            Self::Std(c) => {
                if let Some(mut stdin) = c.stdin.take() {
                    stdin.write_all(bytes)?;
                    let _ = stdin.flush();
                }
                Ok(())
            }
            #[cfg(target_os = "macos")]
            Self::Disclaimed(c) => {
                if let Some(mut stdin) = c.stdin.take() {
                    stdin.write_all(bytes)?;
                    let _ = stdin.flush();
                }
                Ok(())
            }
        }
    }
}

fn managed_child_slot() -> &'static Mutex<Option<ManagedBridgeChild>> {
    static CHILD: OnceLock<Mutex<Option<ManagedBridgeChild>>> = OnceLock::new();
    CHILD.get_or_init(|| Mutex::new(None))
}

fn reap_managed_child_if_exited(expected_pid: Option<u32>) -> Option<bool> {
    let mut guard = managed_child_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let child = guard.as_mut()?;
    if expected_pid.is_some() && Some(child.id()) != expected_pid {
        return None;
    }
    match child.try_wait() {
        Ok(Some(_)) => {
            *guard = None;
            Some(false)
        }
        Ok(None) => Some(true),
        Err(_) => None,
    }
}

fn reap_managed_child_blocking(expected_pid: Option<u32>) {
    let taken = {
        let mut guard = managed_child_slot()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let matches = guard
            .as_ref()
            .is_some_and(|c| expected_pid.is_none() || Some(c.id()) == expected_pid);
        if matches { guard.take() } else { None }
    };
    if let Some(mut child) = taken {
        let _ = child.wait();
    }
}

/// 跨平台 ProxyBridge 底层引擎形态描述。
pub fn current_platform_engine_label() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "macOS NETransparentProxyProvider（上游公证 ProxyBridge.app · 免 TUN 零冲突）"
    }
    #[cfg(target_os = "windows")]
    {
        "Windows WinDivert（插件内置免外挂按进程内核分流）"
    }
    #[cfg(target_os = "linux")]
    {
        "Linux eBPF（插件内置免外挂按进程 Socket 透明代理）"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        "ProxyBridge CLI"
    }
}

/// 跨平台 ProxyBridge 底层引擎形态描述（英文）。
pub fn current_platform_engine_label_en() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "macOS NETransparentProxyProvider (Notarized ProxyBridge.app · No-TUN Zero Conflict)"
    }
    #[cfg(target_os = "windows")]
    {
        "Windows WinDivert (Bundled Per-Process Kernel Proxy)"
    }
    #[cfg(target_os = "linux")]
    {
        "Linux eBPF (Bundled Per-Process Socket Transparent Proxy)"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        "ProxyBridge CLI"
    }
}

/// 返回当前平台对应的官方 ProxyBridge 下载提示。
pub fn current_platform_download_hint_zh() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "下载最新 macOS Universal .pkg（含上游 Apple 公证网络扩展，不改 /etc/hosts、不与 Clash/Surge 冲突），安装后在「系统设置 → 登录项与扩展 → 网络扩展」开启一次 ProxyBridge 即可免 TUN 代理 Gemini.app"
    }
    #[cfg(target_os = "windows")]
    {
        "官方 Windows Gemini 插件包已内置 ProxyBridge（含 WinDivert 驱动），免外部安装器；若使用自编译开发版未内置，可一键下载官方安装包"
    }
    #[cfg(target_os = "linux")]
    {
        "官方 Linux Gemini 插件包已内置自包含 ProxyBridge（eBPF），免外部安装器（需 Linux >= 5.11 与 CAP_BPF/CAP_NET_ADMIN）；若未内置可一键下载"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        "从 GitHub Releases 下载并安装对应平台的 ProxyBridge CLI"
    }
}

/// 解析后的上游代理服务器端点（供 macOS / Windows / Linux 三端 `.pbprofile` 生成器共用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedProxyEndpoint {
    /// 标准化小写类型：`"http"` 或 `"socks5"`。
    pub kind: String,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    /// 规范化后的原始 URL（仅用于展示与比较变更，脱敏不含密码）。
    pub redacted_display: String,
    /// 用于检测代理变更的规范化指纹。
    pub normalized_url: String,
}

fn percent_decode_component(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 将 Swivox 代理 URL 解析为 ProxyBridge 支持的端点参数（支持 `http://`、`https://`、`socks5://`、`socks5h://`）。
pub fn parse_proxy_endpoint(proxy_url: &str) -> anyhow::Result<ParsedProxyEndpoint> {
    let trimmed = proxy_url.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("direct") {
        bail!("当前代理模式为直连或未配置代理地址，无需启动 ProxyBridge。");
    }
    let redacted_input = strip_proxy_credentials_raw(trimmed);
    let parsed = Url::parse(trimmed)
        .with_context(|| format!("代理地址格式非法，无法供 ProxyBridge 解析: {redacted_input}"))?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let kind = match scheme.as_str() {
        "http" | "https" => "http".to_string(),
        "socks5" | "socks5h" => "socks5".to_string(),
        other => bail!("ProxyBridge 仅支持 http:// 与 socks5:// 上游代理，不支持协议: {other}"),
    };
    let host = parsed
        .host_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .with_context(|| format!("代理地址缺少主机名: {redacted_input}"))?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let port = parsed
        .port_or_known_default()
        .or_else(|| (kind == "socks5").then_some(1080))
        .with_context(|| format!("代理地址缺少有效端口（1..=65535）: {redacted_input}"))?;
    if port == 0 {
        bail!("代理端口不能为 0: {redacted_input}");
    }

    let username = (!parsed.username().is_empty())
        .then(|| percent_decode_component(parsed.username()));
    let password = parsed.password().map(percent_decode_component);

    if kind == "socks5"
        && (username.as_deref().is_some_and(|u| u.len() > 255)
            || password.as_deref().is_some_and(|p| p.len() > 255))
    {
        bail!("SOCKS5 代理用户名或密码长度不能超过 255 字节。");
    }

    let redacted_display = format!("{kind}://{host}:{port}");
    Ok(ParsedProxyEndpoint {
        kind,
        host,
        port,
        username,
        password,
        redacted_display,
        normalized_url: trimmed.to_string(),
    })
}

/// 将任意代理 URL 脱敏为仅含 `scheme://host[:port]` 的展示文本，确保账号密码绝不暴露在界面卡片、通知或探测详情中。
fn strip_proxy_credentials_raw(trimmed: &str) -> String {
    if let Ok(mut parsed) = Url::parse(trimmed) {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        return parsed.to_string().trim_end_matches('/').to_string();
    }
    if let Some((_, after_at)) = trimmed.rsplit_once('@') {
        if let Some((scheme, _)) = trimmed.split_once("://") {
            return format!("{scheme}://{after_at}");
        }
        return after_at.to_string();
    }
    trimmed.to_string()
}

pub fn redact_proxy_url_for_display(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("direct")
        || trimmed.eq_ignore_ascii_case("system (direct)")
    {
        return trimmed.to_string();
    }
    if let Ok(ep) = parse_proxy_endpoint(trimmed) {
        return ep.redacted_display;
    }
    strip_proxy_credentials_raw(trimmed)
}

/// 构造 macOS `ProxyBridge` 规则的 `processNames` 字段（对齐上游 `AppRulePattern.swift`）。
///
/// 主程序按 Bundle ID（`com.google.GeminiMacOS`）匹配，应用包内所有辅助进程（如 `Helpers/agy`、
/// `GeminiAppLauncher`）按 `<real_bundle_path>/*` 匹配。
pub fn build_macos_gemini_process_pattern(bundle_path: Option<&str>) -> String {
    let mut patterns = vec![GEMINI_MACOS_BUNDLE_ID.to_string()];
    let raw_bundle = bundle_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("/Applications/Gemini.app");
    let resolved = std::fs::canonicalize(raw_bundle)
        .ok()
        .and_then(|p| p.to_str().map(ToString::to_string))
        .unwrap_or_else(|| raw_bundle.to_string());
    let cleaned = resolved.trim_end_matches('/');
    let is_safe = cleaned.starts_with('/')
        && cleaned.ends_with(".app")
        && !cleaned.contains([';', ',', '*'])
        && !cleaned.chars().any(|c| c.is_control());
    if is_safe {
        patterns.push(format!("{cleaned}/*"));
    }
    patterns.join("; ")
}

/// 构造 Windows / Linux `ProxyBridge` 规则的 `ProcessName` 字段。
pub fn build_win_linux_gemini_process_pattern(custom_exe_path: Option<&str>, is_windows: bool) -> String {
    let mut names: Vec<String> = if is_windows {
        vec!["Gemini.exe".to_string(), "gemini.exe".to_string()]
    } else {
        vec!["Gemini".to_string(), "gemini".to_string()]
    };
    if let Some(raw) = custom_exe_path.map(str::trim).filter(|s| !s.is_empty())
        && let Some(file_name) = Path::new(raw).file_name().and_then(|s| s.to_str())
    {
        let clean = file_name.trim();
        if !clean.is_empty()
            && !clean.contains([';', ',', '*'])
            && !clean.chars().any(|c| c.is_control())
            && !names.iter().any(|existing| existing.eq_ignore_ascii_case(clean))
        {
            names.push(clean.to_string());
        }
    }
    names.join(";")
}

/// 生成 macOS `proxybridge --profile -` 所需的完整 `.pbprofile` JSON（严格对齐上游 `CLIProfile.swift` 与 `RuleManager.swift`）。
pub fn build_macos_pbprofile_json(
    endpoint: &ParsedProxyEndpoint,
    bundle_path: Option<&str>,
    dns_enabled: bool,
) -> serde_json::Value {
    let mut proxy_obj = serde_json::Map::new();
    proxy_obj.insert("id".to_string(), serde_json::json!(SWIVOX_MACOS_PROXY_ID));
    proxy_obj.insert("name".to_string(), serde_json::json!("Swivox Gemini Proxy"));
    proxy_obj.insert("type".to_string(), serde_json::json!(endpoint.kind));
    proxy_obj.insert("host".to_string(), serde_json::json!(endpoint.host));
    proxy_obj.insert("port".to_string(), serde_json::json!(endpoint.port));
    if let Some(ref user) = endpoint.username {
        proxy_obj.insert("username".to_string(), serde_json::json!(user));
    }
    if let Some(ref pass) = endpoint.password {
        proxy_obj.insert("password".to_string(), serde_json::json!(pass));
    }
    proxy_obj.insert("sendDomain".to_string(), serde_json::json!(true));

    let process_names = build_macos_gemini_process_pattern(bundle_path);
    // HTTP 代理不支持转发 UDP，配置为 TCP 避免 ProxyBridge 输出 `[ERROR] UDP can't go through an HTTP proxy`；
    // SOCKS5 代理原生支持 TCP + UDP 转发，保留 BOTH。
    let protocol = if endpoint.kind == "socks5" {
        "BOTH"
    } else {
        "TCP"
    };
    serde_json::json!({
        "name": SWIVOX_PROFILE_NAME,
        "dnsEnabled": dns_enabled,
        "defaultProxyId": SWIVOX_MACOS_PROXY_ID,
        "proxyConfigs": [serde_json::Value::Object(proxy_obj)],
        "proxyRules": [
            {
                "processNames": process_names,
                "targetHosts": "*",
                "targetPorts": "*",
                "protocol": protocol,
                "action": SWIVOX_MACOS_PROXY_ID,
                "enabled": true,
                "includeLocalhost": false
            }
        ]
    })
}

/// 生成 Windows (`ProxyBridge_CLI.exe`) 与 Linux (`ProxyBridge`) 共用的 `.pbprofile` JSON
/// （严格对齐上游 `Windows/cli/main.c` 与 `Linux/profile/pb_profile.c`：注意 `Port` 必须为字符串以兼容 Windows `jstr`）。
pub fn build_win_linux_pbprofile_json(
    endpoint: &ParsedProxyEndpoint,
    custom_exe_path: Option<&str>,
    is_windows: bool,
) -> serde_json::Value {
    let proxy_type = if endpoint.kind == "socks5" {
        "SOCKS5"
    } else {
        "HTTP"
    };
    let protocol = if endpoint.kind == "socks5" {
        "BOTH"
    } else {
        "TCP"
    };
    let process_name = build_win_linux_gemini_process_pattern(custom_exe_path, is_windows);
    serde_json::json!({
        "LocalhostViaProxy": false,
        "DefaultProxyConfigId": 1,
        "IsTrafficLoggingEnabled": false,
        "ProxyConfigs": [
            {
                "Id": 1,
                "Name": "Swivox Gemini Proxy",
                "Type": proxy_type,
                "Host": endpoint.host,
                "Port": endpoint.port.to_string(),
                "Username": endpoint.username.clone().unwrap_or_default(),
                "Password": endpoint.password.clone().unwrap_or_default(),
                "SendDomainToProxy": true
            }
        ],
        "ProxyRules": [
            {
                "Name": "Swivox Gemini",
                "ProcessName": process_name,
                "TargetHosts": "*",
                "TargetDomains": "*",
                "TargetPorts": "*",
                "Protocol": protocol,
                "Action": "PROXY",
                "IsEnabled": true,
                "LocalhostViaProxy": false,
                "ProxyConfigId": 1
            }
        ]
    })
}

fn effective_runtime_dir() -> PathBuf {
    if let Some(p) = TEST_RUNTIME_DIR.with(|slot| slot.borrow().clone()) {
        return p;
    }
    let acc = effective_gemini_accounts_path();
    acc.parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf()
}

pub fn proxy_bridge_state_path() -> PathBuf {
    effective_runtime_dir().join("proxy-bridge-state.json")
}

pub fn proxy_bridge_log_path() -> PathBuf {
    effective_runtime_dir().join("proxy-bridge.log")
}

pub fn proxy_bridge_profile_path() -> PathBuf {
    effective_runtime_dir().join("swivox-gemini.pbprofile")
}

pub fn proxy_bridge_downloads_dir() -> PathBuf {
    effective_runtime_dir().join("downloads")
}

pub fn proxy_bridge_tools_dir() -> PathBuf {
    effective_runtime_dir().join("tools")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyBridgeReleaseAsset {
    pub tag_name: String,
    pub asset_name: String,
    pub download_url: String,
    pub size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256_hex: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyBridgeInstallOutcome {
    pub tag_name: String,
    pub asset_name: String,
    pub local_path: String,
    pub sha256_verified: bool,
    pub reused_cache: bool,
    pub installer_launched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_binary_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedProxyBridgeRuntime {
    pub pid: u32,
    pub proxy_url: String,
    pub redacted_proxy: String,
    pub process_pattern: String,
    pub dns_enabled: bool,
    pub started_at: i64,
    #[serde(default)]
    pub awaiting_approval: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyBridgeStatus {
    pub installed: bool,
    /// 是否正使用随 Gemini 插件包内置分发的 ProxyBridge 运行时（Windows / Linux 免外挂模式；macOS 始终为 `false`）。
    #[serde(default)]
    pub bundled: bool,
    pub cli_path: Option<String>,
    pub app_bundle_path: Option<String>,
    pub version: Option<String>,
    pub gui_running: bool,
    pub managed_running: bool,
    pub managed_pid: Option<u32>,
    pub active_proxy_display: Option<String>,
    pub active_process_pattern: Option<String>,
    pub awaiting_approval: bool,
    pub last_log_line: Option<String>,
    pub last_error: Option<String>,
    #[serde(default)]
    pub cached_installer_path: Option<String>,
}

/// 插件内置 ProxyBridge 运行时元数据（由 `scripts/fetch-proxybridge-runtime.mjs` 在打包期生成）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundledProxyBridgeMetadata {
    pub version: String,
    #[serde(default)]
    pub tag_name: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
}

/// 解析到的插件内置 ProxyBridge 运行时信息（仅 Windows / Linux 使用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundledProxyBridgeBinary {
    pub binary_path: PathBuf,
    pub runtime_dir: PathBuf,
    pub version: Option<String>,
}

/// 完整的 ProxyBridge 探测结果（含是否来自插件内置运行时）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyBridgeDiscovery {
    pub cli_path: Option<PathBuf>,
    pub app_bundle_path: Option<PathBuf>,
    pub version: Option<String>,
    pub bundled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyBridgeStartOutcome {
    /// 已就绪并正在免 TUN 透明代理目标进程。
    Running {
        pid: u32,
        reused_existing: bool,
        redacted_proxy: String,
    },
    /// macOS 首次启用系统扩展，等待用户在「系统设置 → 隐私与安全性」点击一次允许。
    AwaitingSystemApproval {
        pid: u32,
        redacted_proxy: String,
    },
    /// 当前模式为直连或未配置上游代理，已确保停止托管的 ProxyBridge。
    SkippedDirect,
    /// 本机未安装 ProxyBridge（`auto` 模式下优雅降级为纯环境变量启动）。
    NotInstalled,
    /// 用户显式关闭了 ProxyBridge 联动（`disabled`）。
    Disabled,
}

fn find_in_path(names: &[&str]) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

#[cfg(any(target_os = "macos", test))]
fn extract_plist_short_version(plist_path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(plist_path).ok()?;
    let key = "<key>CFBundleShortVersionString</key>";
    let idx = raw.find(key)?;
    let rest = &raw[idx + key.len()..];
    let s_start = rest.find("<string>")? + "<string>".len();
    let s_end = rest[s_start..].find("</string>")?;
    let val = rest[s_start..s_start + s_end].trim();
    (!val.is_empty()).then(|| val.to_string())
}

fn read_bundled_proxy_bridge_version(bundled_dir: &Path) -> Option<String> {
    let meta_path = bundled_dir.join(BUNDLED_PROXY_BRIDGE_META_FILE);
    let raw = std::fs::read_to_string(meta_path).ok()?;
    let meta: BundledProxyBridgeMetadata = serde_json::from_str(&raw).ok()?;
    let trimmed = meta.version.trim().trim_start_matches(['v', 'V']);
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// 从插件安装目录或当前插件可执行文件路径推导 `runtime/proxybridge` 目录。
pub fn resolve_bundled_proxy_bridge_dir_from(
    plugin_dir: Option<&Path>,
    current_exe: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(dir) = plugin_dir {
        let cand = dir.join(BUNDLED_PROXY_BRIDGE_REL_DIR);
        if cand.is_dir() {
            return Some(cand);
        }
    }
    if let Some(exe) = current_exe
        && let Some(plugin_root) = exe.parent().and_then(Path::parent)
    {
        let cand = plugin_root.join(BUNDLED_PROXY_BRIDGE_REL_DIR);
        if cand.is_dir() {
            return Some(cand);
        }
    }
    None
}

/// 获取当前插件安装目录下的内置 ProxyBridge 运行时目录（如存在）。
pub fn bundled_proxy_bridge_dir() -> Option<PathBuf> {
    let plugin_dir = current_runtime_plugin_dir();
    if is_gemini_plugin_dir_overridden_for_tests() {
        return resolve_bundled_proxy_bridge_dir_from(plugin_dir.as_deref(), None);
    }
    let exe = std::env::current_exe().ok();
    resolve_bundled_proxy_bridge_dir_from(plugin_dir.as_deref(), exe.as_deref())
}

/// 在指定 `runtime/proxybridge` 目录中校验并解析内置 ProxyBridge 可执行文件。
///
/// 按方案 B 跨平台策略：
/// - **Windows**：要求 `ProxyBridge_CLI.exe`、`ProxyBridgeCore.dll`、`WinDivert.dll`、`WinDivert64.sys` 同目录齐备；
/// - **Linux**：要求自包含 `ProxyBridge`（或 `proxybridge`）二进制存在；
/// - **macOS**：显式返回 `None`（macOS 使用上游公证 `/Applications/ProxyBridge.app`，绝不加载未公证内置副本）。
pub fn discover_bundled_proxy_bridge_for_os(
    bundled_dir: &Path,
    target_os: &str,
) -> Option<BundledProxyBridgeBinary> {
    if !bundled_dir.is_dir() {
        return None;
    }
    let os_norm = target_os.trim().to_ascii_lowercase();
    match os_norm.as_str() {
        "macos" | "darwin" => None,
        "windows" => {
            let all_present = BUNDLED_WINDOWS_REQUIRED_FILES
                .iter()
                .all(|name| bundled_dir.join(name).is_file());
            if !all_present {
                return None;
            }
            Some(BundledProxyBridgeBinary {
                binary_path: bundled_dir.join("ProxyBridge_CLI.exe"),
                runtime_dir: bundled_dir.to_path_buf(),
                version: read_bundled_proxy_bridge_version(bundled_dir),
            })
        }
        "linux" => {
            let bin = ["ProxyBridge", "proxybridge"]
                .iter()
                .map(|name| bundled_dir.join(name))
                .find(|p| p.is_file())?;
            Some(BundledProxyBridgeBinary {
                binary_path: bin,
                runtime_dir: bundled_dir.to_path_buf(),
                version: read_bundled_proxy_bridge_version(bundled_dir),
            })
        }
        _ => None,
    }
}

/// 探测当前操作系统对应的插件内置 ProxyBridge 运行时（仅 Windows / Linux 会返回 `Some`）。
pub fn discover_bundled_proxy_bridge() -> Option<BundledProxyBridgeBinary> {
    let dir = bundled_proxy_bridge_dir()?;
    discover_bundled_proxy_bridge_for_os(&dir, std::env::consts::OS)
}

/// 计算拉起 ProxyBridge CLI 时应当绑定的工作目录：
/// - Windows / Linux：设为二进制所在父目录，确保 `ProxyBridge_CLI.exe` 稳定加载同目录的 `ProxyBridgeCore.dll` 与 `WinDivert.dll`/`WinDivert64.sys`；
/// - macOS：无需切换工作目录。
pub fn proxy_bridge_spawn_working_dir(cli_bin: &Path, is_macos: bool) -> Option<PathBuf> {
    if is_macos {
        return None;
    }
    cli_bin
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
}

/// 探测本机安装的 ProxyBridge CLI / App 路径、版本与是否来自插件内置运行时。
pub fn discover_proxy_bridge_detailed() -> ProxyBridgeDiscovery {
    if let Some(p) = TEST_BINARY_PATH.with(|slot| slot.borrow().clone()) {
        let found = p.is_file().then_some(p);
        let ver = found.as_ref().map(|_| "test-stub".to_string());
        let bundled = found.is_some()
            && TEST_BUNDLED_OVERRIDE.with(|slot| slot.borrow().unwrap_or(false));
        return ProxyBridgeDiscovery {
            cli_path: found,
            app_bundle_path: None,
            version: ver,
            bundled,
        };
    }

    #[cfg(target_os = "macos")]
    {
        let app_bundle = PathBuf::from(PROXY_BRIDGE_MACOS_APP_PATH);
        let app_found = app_bundle.is_dir().then_some(app_bundle.clone());
        let version = app_found
            .as_ref()
            .and_then(|b| extract_plist_short_version(&b.join("Contents/Info.plist")));
        let candidates = [
            PathBuf::from("/usr/local/bin/proxybridge"),
            PathBuf::from("/opt/homebrew/bin/proxybridge"),
            app_bundle.join("Contents/MacOS/ProxyBridge"),
        ];
        for cand in candidates {
            if cand.is_file() {
                return ProxyBridgeDiscovery {
                    cli_path: Some(cand),
                    app_bundle_path: app_found,
                    version,
                    bundled: false,
                };
            }
        }
        if let Some(in_path) = find_in_path(&["proxybridge"]) {
            return ProxyBridgeDiscovery {
                cli_path: Some(in_path),
                app_bundle_path: app_found,
                version,
                bundled: false,
            };
        }
        ProxyBridgeDiscovery {
            cli_path: None,
            app_bundle_path: app_found,
            version,
            bundled: false,
        }
    }

    #[cfg(target_os = "windows")]
    {
        // 1. 优先使用随 Gemini 插件包内置分发的 ProxyBridge（免外部安装器）
        if let Some(bundled) = discover_bundled_proxy_bridge() {
            return ProxyBridgeDiscovery {
                cli_path: Some(bundled.binary_path),
                app_bundle_path: None,
                version: bundled.version,
                bundled: true,
            };
        }
        // 2. 回退到本机用户手动/历史安装目录
        let mut candidates = vec![effective_runtime_dir().join("tools").join("ProxyBridge_CLI.exe")];
        if let Ok(pf) = std::env::var("ProgramFiles") {
            candidates.push(PathBuf::from(&pf).join("ProxyBridge").join("ProxyBridge_CLI.exe"));
        }
        if let Ok(pf86) = std::env::var("ProgramFiles(x86)") {
            candidates.push(PathBuf::from(&pf86).join("ProxyBridge").join("ProxyBridge_CLI.exe"));
        }
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            candidates.push(
                PathBuf::from(&local)
                    .join("Programs")
                    .join("ProxyBridge")
                    .join("ProxyBridge_CLI.exe"),
            );
        }
        for cand in candidates {
            if cand.is_file() {
                return ProxyBridgeDiscovery {
                    cli_path: Some(cand),
                    app_bundle_path: None,
                    version: None,
                    bundled: false,
                };
            }
        }
        if let Some(in_path) = find_in_path(&["ProxyBridge_CLI.exe", "proxybridge.exe"]) {
            return ProxyBridgeDiscovery {
                cli_path: Some(in_path),
                app_bundle_path: None,
                version: None,
                bundled: false,
            };
        }
        ProxyBridgeDiscovery::default()
    }

    #[cfg(target_os = "linux")]
    {
        // 1. 优先使用随 Gemini 插件包内置分发的 ProxyBridge（免外部安装器）
        if let Some(bundled) = discover_bundled_proxy_bridge() {
            return ProxyBridgeDiscovery {
                cli_path: Some(bundled.binary_path),
                app_bundle_path: None,
                version: bundled.version,
                bundled: true,
            };
        }
        // 2. 回退到插件数据 tools/ 或系统路径
        let mut candidates = vec![
            proxy_bridge_tools_dir().join("ProxyBridge"),
            proxy_bridge_tools_dir().join("proxybridge"),
            PathBuf::from("/usr/local/bin/ProxyBridge"),
            PathBuf::from("/usr/local/bin/proxybridge"),
            PathBuf::from("/usr/bin/ProxyBridge"),
            PathBuf::from("/usr/bin/proxybridge"),
        ];
        if let Some(base) = directories::BaseDirs::new() {
            candidates.push(base.home_dir().join(".local/bin/ProxyBridge"));
            candidates.push(base.home_dir().join(".local/bin/proxybridge"));
        }
        for cand in candidates {
            if cand.is_file() {
                return ProxyBridgeDiscovery {
                    cli_path: Some(cand),
                    app_bundle_path: None,
                    version: None,
                    bundled: false,
                };
            }
        }
        if let Some(in_path) = find_in_path(&["ProxyBridge", "proxybridge"]) {
            return ProxyBridgeDiscovery {
                cli_path: Some(in_path),
                app_bundle_path: None,
                version: None,
                bundled: false,
            };
        }
        ProxyBridgeDiscovery::default()
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        ProxyBridgeDiscovery::default()
    }
}

/// 探测本机安装的 ProxyBridge CLI / App 路径与版本。
pub fn discover_proxy_bridge_binary() -> (Option<PathBuf>, Option<PathBuf>, Option<String>) {
    let d = discover_proxy_bridge_detailed();
    (d.cli_path, d.app_bundle_path, d.version)
}

fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    if let Some(alive) = reap_managed_child_if_exited(Some(pid)) {
        return alive;
    }
    #[cfg(unix)]
    {
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }
    #[cfg(windows)]
    {
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .map(|o| {
                o.status.success()
                    && String::from_utf8_lossy(&o.stdout).contains(&pid.to_string())
            })
            .unwrap_or(false)
    }
}

/// 解析 Windows `tasklist /FI "PID eq <pid>" /FO CSV /NH` 输出，校验目标 PID 的进程映像名确实属于 `ProxyBridge`，
/// 彻底防止系统重启或进程异常退出后 PID 被其他无辜程序复用时误执行 `taskkill /T /F`。
pub fn windows_tasklist_matches_proxy_bridge(csv_stdout: &str, expected_pid: u32) -> bool {
    let target_pid_str = expected_pid.to_string();
    for line in csv_stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || !trimmed.starts_with('"') {
            continue;
        }
        let cols: Vec<&str> = trimmed
            .split("\",\"")
            .map(|s| s.trim_matches('"').trim())
            .collect();
        if cols.len() < 2 {
            continue;
        }
        let image_lower = cols[0].to_ascii_lowercase();
        let pid_col = cols[1];
        if pid_col == target_pid_str && image_lower.contains("proxybridge") {
            return true;
        }
    }
    false
}

fn is_managed_proxy_bridge_pid_valid(pid: u32) -> bool {
    if !is_pid_alive(pid) {
        return false;
    }
    if TEST_BINARY_PATH.with(|slot| slot.borrow().is_some()) {
        return true;
    }
    #[cfg(unix)]
    {
        let Ok(out) = Command::new("ps")
            .args(["-o", "state=,command=", "-p", &pid.to_string()])
            .output()
        else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let trimmed = text.trim();
        if trimmed.starts_with('Z') {
            return false;
        }
        let cmd = trimmed.to_ascii_lowercase();
        cmd.contains("proxybridge") && cmd.contains("--profile")
    }
    #[cfg(windows)]
    {
        Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .output()
            .map(|o| {
                o.status.success()
                    && windows_tasklist_matches_proxy_bridge(
                        &String::from_utf8_lossy(&o.stdout),
                        pid,
                    )
            })
            .unwrap_or(false)
    }
}

/// 检测 macOS 上是否正有独立运行的 `ProxyBridge.app` GUI（与 CLI 互斥控制同一个系统扩展）。
pub fn detect_proxy_bridge_gui_running(managed_pid: Option<u32>) -> bool {
    if let Some(over) = TEST_GUI_RUNNING_OVERRIDE.with(|slot| *slot.borrow()) {
        return over;
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(out) = Command::new("ps").args(["-axo", "pid=,args="]).output() else {
            return false;
        };
        if !out.status.success() {
            return false;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let trimmed = line.trim();
            let mut parts = trimmed.splitn(2, char::is_whitespace);
            let Some(Ok(pid)) = parts.next().map(|s| s.trim().parse::<u32>()) else {
                continue;
            };
            if Some(pid) == managed_pid {
                continue;
            }
            let args = parts.next().unwrap_or("").trim();
            if args.contains("ProxyBridge.app/Contents/MacOS/ProxyBridge")
                && !args.contains("--profile")
                && !args.contains("--cli")
            {
                return true;
            }
        }
        false
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = managed_pid;
        false
    }
}

/// 优雅请求退出 `ProxyBridge.app` GUI，以便 Swivox 托管的 CLI 接管 macOS 系统扩展。
pub fn quit_proxy_bridge_gui() -> anyhow::Result<bool> {
    #[cfg(target_os = "macos")]
    {
        if !detect_proxy_bridge_gui_running(None) {
            return Ok(false);
        }
        let _ = Command::new("/usr/bin/osascript")
            .args(["-e", r#"tell application id "com.interceptsuite.ProxyBridge" to quit"#])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        for _ in 0..15 {
            std::thread::sleep(Duration::from_millis(200));
            if !detect_proxy_bridge_gui_running(None) {
                return Ok(true);
            }
        }
        Ok(!detect_proxy_bridge_gui_running(None))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(false)
    }
}

fn load_managed_runtime() -> Option<ManagedProxyBridgeRuntime> {
    let path = proxy_bridge_state_path();
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn save_managed_runtime(rt: &ManagedProxyBridgeRuntime) -> anyhow::Result<()> {
    let path = proxy_bridge_state_path();
    let bytes = serde_json::to_vec_pretty(rt)?;
    swivox_core::settings::atomic_write_private(&path, &bytes)
        .with_context(|| format!("写入 ProxyBridge 状态文件失败: {}", path.display()))
}

fn clear_managed_runtime_file() {
    let path = proxy_bridge_state_path();
    if path.is_file() {
        let _ = std::fs::remove_file(path);
    }
}

/// 读取日志文件尾部最多 64 KiB 原始字节，避免长驻进程日志体积增长导致重复全量读取。
fn read_tail_log_bytes(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len > max_bytes {
        let _ = file.seek(SeekFrom::End(-(max_bytes as i64)));
    }
    let mut buf = Vec::with_capacity(len.min(max_bytes) as usize);
    file.read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// 清洗 ProxyBridge 日志原始字节（剔除文件偏移竞争残留的 `\0` 空字节与控制字符）并提取最新状态摘要。
pub fn summarize_proxy_bridge_log_bytes(
    raw_bytes: &[u8],
) -> (Option<String>, Option<String>, bool, bool) {
    let decoded = String::from_utf8_lossy(raw_bytes);
    let mut last_line: Option<String> = None;
    let mut last_error: Option<String> = None;
    let mut awaiting = false;
    let mut ready = false;
    for raw_line in decoded.lines() {
        let without_nul = raw_line.replace('\0', "");
        let trimmed = without_nul.trim_matches(|c: char| c.is_whitespace() || c.is_control());
        if trimmed.is_empty() {
            continue;
        }
        last_line = Some(trimmed.to_string());
        if trimmed.contains("ERROR:") || trimmed.starts_with("Error:") {
            last_error = Some(trimmed.to_string());
        }
        if trimmed.contains("waiting for your approval") {
            awaiting = true;
        }
        if trimmed.contains("Redirecting traffic")
            || trimmed.contains("rules applied")
            || trimmed.contains("ProxyBridge started")
            || trimmed.contains("Press Ctrl+C")
        {
            ready = true;
            awaiting = false;
            last_error = None;
        }
    }
    (last_line, last_error, awaiting, ready)
}

fn read_recent_log_summary() -> (Option<String>, Option<String>, bool, bool) {
    let path = proxy_bridge_log_path();
    let Some(raw_bytes) = read_tail_log_bytes(&path, 64 * 1024) else {
        return (None, None, false, false);
    };
    summarize_proxy_bridge_log_bytes(&raw_bytes)
}

fn find_cached_installer_path() -> Option<String> {
    let dir = proxy_bridge_downloads_dir();
    let rd = std::fs::read_dir(dir).ok()?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        let matches_platform = if cfg!(target_os = "macos") {
            lower.ends_with(".pkg")
        } else if cfg!(target_os = "windows") {
            lower.ends_with(".exe")
        } else {
            lower.ends_with(".tar.gz")
        };
        if !matches_platform || lower.ends_with(".part") {
            continue;
        }
        let mtime = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .unwrap_or(std::time::UNIX_EPOCH);
        if best.as_ref().is_none_or(|(prev, _)| mtime > *prev) {
            best = Some((mtime, path));
        }
    }
    best.map(|(_, p)| p.display().to_string())
}

/// 查询当前本机 ProxyBridge 安装与托管运行状态。
pub fn inspect_proxy_bridge_status() -> ProxyBridgeStatus {
    let discovery = discover_proxy_bridge_detailed();
    let installed = discovery.cli_path.is_some();
    let mut rt = load_managed_runtime();
    let managed_running = rt
        .as_ref()
        .is_some_and(|r| is_managed_proxy_bridge_pid_valid(r.pid));
    if rt.is_some() && !managed_running {
        clear_managed_runtime_file();
        rt = None;
    }
    let managed_pid = rt.as_ref().map(|r| r.pid);
    let gui_running = detect_proxy_bridge_gui_running(managed_pid);
    let (last_log_line, last_error, log_awaiting, log_ready) = read_recent_log_summary();
    let cached_installer_path = (!installed).then(find_cached_installer_path).flatten();

    if managed_running
        && log_ready
        && let Some(ref mut rt_mut) = rt
        && rt_mut.awaiting_approval
    {
        rt_mut.awaiting_approval = false;
        let _ = save_managed_runtime(rt_mut);
    }

    ProxyBridgeStatus {
        installed,
        bundled: discovery.bundled,
        cli_path: discovery.cli_path.map(|p| p.display().to_string()),
        app_bundle_path: discovery.app_bundle_path.map(|p| p.display().to_string()),
        version: discovery.version,
        gui_running,
        managed_running,
        managed_pid,
        active_proxy_display: rt.as_ref().map(|r| r.redacted_proxy.clone()),
        active_process_pattern: rt.as_ref().map(|r| r.process_pattern.clone()),
        awaiting_approval: managed_running
            && !log_ready
            && (log_awaiting || rt.as_ref().is_some_and(|r| r.awaiting_approval)),
        last_log_line,
        last_error: if managed_running { None } else { last_error },
        cached_installer_path,
    }
}

/// 优雅停止由 Swivox 托管启动的 `ProxyBridge` 进程（先发送 `SIGTERM` 让系统扩展清理规则并停止隧道）。
pub fn stop_managed_proxy_bridge() -> anyhow::Result<bool> {
    let _guard = lock_runtime();
    stop_managed_proxy_bridge_unlocked()
}

fn stop_managed_proxy_bridge_unlocked() -> anyhow::Result<bool> {
    let Some(rt) = load_managed_runtime() else {
        return Ok(false);
    };
    clear_managed_runtime_file();
    if !is_managed_proxy_bridge_pid_valid(rt.pid) {
        return Ok(false);
    }

    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .args(["-TERM", &rt.pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(200));
            let _ = reap_managed_child_if_exited(Some(rt.pid));
            if !is_pid_alive(rt.pid) {
                reap_managed_child_blocking(Some(rt.pid));
                return Ok(true);
            }
        }
        let _ = Command::new("kill")
            .args(["-KILL", &rt.pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        std::thread::sleep(Duration::from_millis(150));
        reap_managed_child_blocking(Some(rt.pid));
    }

    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &rt.pid.to_string(), "/T"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(200));
            let _ = reap_managed_child_if_exited(Some(rt.pid));
            if !is_pid_alive(rt.pid) {
                reap_managed_child_blocking(Some(rt.pid));
                return Ok(true);
            }
        }
        let _ = Command::new("taskkill")
            .args(["/PID", &rt.pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        reap_managed_child_blocking(Some(rt.pid));
    }

    Ok(true)
}

/// 按当前配置启动或热更新 Swivox 托管的 `ProxyBridge` 透明代理进程。
///
/// - `bridge_mode`: `"auto"` | `"enabled"` | `"disabled"`
/// - `effective_proxy`: 解析后的上游代理地址（`None` 或 `"direct"` 时停止托管隧道并返回 `SkippedDirect`）
/// - `target_path`: macOS `Gemini.app` 路径，或 Windows/Linux 可执行文件路径
/// - `dns_enabled`: macOS `NEDNSProxyProvider` 开关（默认 `true`，配合 `sendDomain: true` 防 DNS 污染）
/// - `force_restart`: 是否强制重启已运行的同配置实例
pub fn ensure_proxy_bridge_for_gemini(
    bridge_mode: &str,
    effective_proxy: Option<&str>,
    target_path: Option<&str>,
    dns_enabled: bool,
    force_restart: bool,
) -> anyhow::Result<ProxyBridgeStartOutcome> {
    let mode = bridge_mode.trim().to_ascii_lowercase();
    if mode == "disabled" {
        let _ = stop_managed_proxy_bridge();
        return Ok(ProxyBridgeStartOutcome::Disabled);
    }

    let Some(raw_proxy) = effective_proxy
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("direct"))
    else {
        let _ = stop_managed_proxy_bridge();
        return Ok(ProxyBridgeStartOutcome::SkippedDirect);
    };

    let endpoint = parse_proxy_endpoint(raw_proxy)?;

    let (cli_opt, _app_opt, _ver) = discover_proxy_bridge_binary();
    let Some(cli_bin) = cli_opt else {
        if mode == "enabled" {
            bail!(
                "已启用 ProxyBridge 免 TUN 强制代理，但本机尚未安装 ProxyBridge。请先从 {} 下载并安装。",
                PROXY_BRIDGE_RELEASES_URL
            );
        }
        return Ok(ProxyBridgeStartOutcome::NotInstalled);
    };

    let _guard = lock_runtime();

    let use_macos_layout = cfg!(target_os = "macos");
    let process_pattern = if use_macos_layout {
        build_macos_gemini_process_pattern(target_path)
    } else {
        build_win_linux_gemini_process_pattern(target_path, cfg!(target_os = "windows"))
    };

    // 若已由 Swivox 托管运行且配置完全一致，直接复用现有透明代理会话避免断流
    if !force_restart
        && let Some(existing) = load_managed_runtime()
        && is_managed_proxy_bridge_pid_valid(existing.pid)
        && existing.proxy_url == endpoint.normalized_url
        && existing.process_pattern == process_pattern
        && existing.dns_enabled == dns_enabled
    {
        let (_, _, log_awaiting, log_ready) = read_recent_log_summary();
        if !log_ready && (log_awaiting || existing.awaiting_approval) {
            return Ok(ProxyBridgeStartOutcome::AwaitingSystemApproval {
                pid: existing.pid,
                redacted_proxy: existing.redacted_proxy,
            });
        }
        return Ok(ProxyBridgeStartOutcome::Running {
            pid: existing.pid,
            reused_existing: true,
            redacted_proxy: existing.redacted_proxy,
        });
    }

    if detect_proxy_bridge_gui_running(load_managed_runtime().map(|r| r.pid)) {
        // 先尝试优雅关闭独立 ProxyBridge.app GUI 以便无缝交接给 Swivox CLI 托管；若仍未退出则明确提示
        let _ = quit_proxy_bridge_gui();
        if detect_proxy_bridge_gui_running(load_managed_runtime().map(|r| r.pid)) {
            bail!(
                "检测到 ProxyBridge 桌面窗口正在运行（macOS 同一时间仅允许 GUI 或 Swivox 托管 CLI 之一控制系统扩展）。请先退出 ProxyBridge 窗口，或点击卡片中的「退出 ProxyBridge GUI」后重试。"
            );
        }
    }

    // 代理节点或目标变化时，先优雅停掉旧实例再以新规则拉起
    let _ = stop_managed_proxy_bridge_unlocked();

    let profile_val = if use_macos_layout {
        build_macos_pbprofile_json(&endpoint, target_path, dns_enabled)
    } else {
        build_win_linux_pbprofile_json(&endpoint, target_path, cfg!(target_os = "windows"))
    };
    let profile_bytes = serde_json::to_vec_pretty(&profile_val)?;

    let runtime_dir = effective_runtime_dir();
    std::fs::create_dir_all(&runtime_dir)
        .with_context(|| format!("创建 ProxyBridge 运行目录失败: {}", runtime_dir.display()))?;

    let profile_file = proxy_bridge_profile_path();
    swivox_core::settings::atomic_write(&profile_file, &profile_bytes)
        .with_context(|| format!("写入 ProxyBridge 配置文件失败: {}", profile_file.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&profile_file, std::fs::Permissions::from_mode(0o600));
    }

    // 将 stdout/stderr 重定向到持久日志文件：
    // 先 unlink 旧路径彻底解绑可能尚在退出中的旧进程句柄（防止旧文件偏移导致前导 \0 空洞），并以 O_APPEND 原子追加模式打开新文件。
    let log_file_path = proxy_bridge_log_path();
    let _ = std::fs::remove_file(&log_file_path);
    let log_stdout: File = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_file_path)
        .with_context(|| format!("创建 ProxyBridge 日志文件失败: {}", log_file_path.display()))?;
    let log_stderr = log_stdout
        .try_clone()
        .with_context(|| "复制 ProxyBridge 日志句柄失败")?;

    #[cfg(target_os = "macos")]
    let mut child = {
        // macOS 上使用带 responsibility_spawnattrs_setdisclaim 的 posix_spawn 启动 ProxyBridge CLI，
        // 避免 ProxyBridge 申请网络扩展或系统权限时被归因到 Swivox.app。
        let mut dcmd = swivox_core::macos_spawn::DisclaimedCommand::new(&cli_bin);
        if let Some(work_dir) = proxy_bridge_spawn_working_dir(&cli_bin, use_macos_layout) {
            dcmd.current_dir(work_dir);
        }
        if use_macos_layout {
            dcmd.args(build_macos_proxy_bridge_cli_args(&cli_bin))
                .stdin(swivox_core::macos_spawn::DisclaimedStdio::Piped)
                .stdout(swivox_core::macos_spawn::DisclaimedStdio::File(log_stdout))
                .stderr(swivox_core::macos_spawn::DisclaimedStdio::File(log_stderr));
        } else {
            dcmd.arg("--profile")
                .arg(&profile_file)
                .args(["--verbose", "1"])
                .stdin(swivox_core::macos_spawn::DisclaimedStdio::Null)
                .stdout(swivox_core::macos_spawn::DisclaimedStdio::File(log_stdout))
                .stderr(swivox_core::macos_spawn::DisclaimedStdio::File(log_stderr));
        }
        ManagedBridgeChild::Disclaimed(
            dcmd.spawn()
                .with_context(|| format!("启动 ProxyBridge 失败: {}", cli_bin.display()))?,
        )
    };

    #[cfg(not(target_os = "macos"))]
    let mut child = {
        let mut cmd = Command::new(&cli_bin);
        if let Some(work_dir) = proxy_bridge_spawn_working_dir(&cli_bin, use_macos_layout) {
            cmd.current_dir(work_dir);
        }
        #[cfg(target_os = "linux")]
        {
            // 若内置二进制在解压后缺失可执行位，尽量补齐 0o755（绝不调用 sudo）
            use std::os::unix::fs::PermissionsExt as _;
            if let Ok(meta) = std::fs::metadata(&cli_bin)
                && (meta.permissions().mode() & 0o111) == 0
            {
                let _ = std::fs::set_permissions(&cli_bin, std::fs::Permissions::from_mode(0o755));
            }
        }
        if use_macos_layout {
            cmd.args(build_macos_proxy_bridge_cli_args(&cli_bin))
                .stdin(Stdio::piped())
                .stdout(Stdio::from(log_stdout))
                .stderr(Stdio::from(log_stderr));
        } else {
            cmd.arg("--profile")
                .arg(&profile_file)
                .args(["--verbose", "1"])
                .stdin(Stdio::null())
                .stdout(Stdio::from(log_stdout))
                .stderr(Stdio::from(log_stderr));
        }

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }

        ManagedBridgeChild::Std(
            cmd.spawn()
                .with_context(|| format!("启动 ProxyBridge 失败: {}", cli_bin.display()))?,
        )
    };

    if use_macos_layout {
        // 写入后显式 drop 关闭 stdin 触发 EOF，让 CLIRunner.readStandardInput() 立刻进入激活与隧道启动流程
        child
            .write_stdin_and_close(&profile_bytes)
            .with_context(|| "向 macOS ProxyBridge 写入配置失败")?;
    }

    let pid = child.id();
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut awaiting_approval = false;
    let mut ready = false;

    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            let log_bytes = read_tail_log_bytes(&log_file_path, 64 * 1024).unwrap_or_default();
            let log_text = String::from_utf8_lossy(&log_bytes).replace('\0', "");
            let (last_line, last_err, _, _) = summarize_proxy_bridge_log_bytes(&log_bytes);
            let err_line = last_err
                .or(last_line)
                .unwrap_or_else(|| "未知错误".to_string());
            let hint = format_platform_exit_permission_hint(&log_text, &cli_bin);
            bail!(
                "ProxyBridge 启动后异常退出（exit={}）：{}{}",
                status.code().unwrap_or(-1),
                err_line,
                hint
            );
        }

        if let Some(log_bytes) = read_tail_log_bytes(&log_file_path, 64 * 1024) {
            let (_, _, is_awaiting, is_ready) = summarize_proxy_bridge_log_bytes(&log_bytes);
            if is_ready {
                ready = true;
                awaiting_approval = false;
                break;
            }
            if is_awaiting {
                awaiting_approval = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }

    let runtime = ManagedProxyBridgeRuntime {
        pid,
        proxy_url: endpoint.normalized_url.clone(),
        redacted_proxy: endpoint.redacted_display.clone(),
        process_pattern,
        dns_enabled,
        started_at: Utc::now().timestamp(),
        awaiting_approval,
    };
    save_managed_runtime(&runtime)?;

    // 持有 Child 句柄供后续 `is_pid_alive` / `stop_managed_proxy_bridge` 及时 `try_wait()` 回收，杜绝 Unix 僵尸进程。
    if let Ok(mut slot) = managed_child_slot().lock() {
        *slot = Some(child);
    }

    if awaiting_approval && !ready {
        return Ok(ProxyBridgeStartOutcome::AwaitingSystemApproval {
            pid,
            redacted_proxy: endpoint.redacted_display,
        });
    }

    Ok(ProxyBridgeStartOutcome::Running {
        pid,
        reused_existing: false,
        redacted_proxy: endpoint.redacted_display,
    })
}

/// 当 Windows / Linux 下 ProxyBridge 因缺少管理员权限或 eBPF 能力退出时，附加清晰的一次性授权提示（绝不自动调用 sudo）。
fn format_platform_exit_permission_hint(log_text: &str, cli_bin: &Path) -> String {
    let lower = log_text.to_ascii_lowercase();
    #[cfg(target_os = "windows")]
    {
        let _ = cli_bin;
        if lower.contains("administrator")
            || lower.contains("access is denied")
            || lower.contains("windivert")
            || lower.contains("privilege")
        {
            return "（提示：Windows WinDivert 按进程内核分流需要管理员权限，请右键「以管理员身份运行」Swivox 后重试）"
                .to_string();
        }
    }
    #[cfg(target_os = "linux")]
    {
        if lower.contains("operation not permitted")
            || lower.contains("permission denied")
            || lower.contains("must be run as root")
            || lower.contains("cap_bpf")
            || lower.contains("eperm")
            || lower.contains("bpf")
        {
            return format!(
                "（提示：Linux eBPF 免 TUN 透明代理需一次性赋予能力，请在终端执行：sudo setcap cap_net_admin,cap_bpf,cap_perfmon=eip \"{}\"）",
                cli_bin.display()
            );
        }
    }
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        let _ = (lower, cli_bin);
    }
    String::new()
}

/// 构造 macOS 调用 ProxyBridge CLI 的参数列表：
/// `/usr/local/bin/proxybridge` 包装脚本会自动附带 `--cli`，若直接回退到
/// `/Applications/ProxyBridge.app/Contents/MacOS/ProxyBridge` 则必须显式传入 `--cli`。
pub fn build_macos_proxy_bridge_cli_args(cli_bin: &Path) -> Vec<String> {
    let mut args = Vec::with_capacity(5);
    let path_str = cli_bin.to_string_lossy();
    if path_str.contains(".app/Contents/MacOS/") {
        args.push("--cli".to_string());
    }
    args.push("--profile".to_string());
    args.push("-".to_string());
    args.push("--verbose".to_string());
    args.push("1".to_string());
    args
}

fn parse_sha256_digest_hex(raw: Option<&str>) -> Option<String> {
    let text = raw?.trim();
    let hex_part = text
        .strip_prefix("sha256:")
        .or_else(|| text.strip_prefix("SHA256:"))
        .unwrap_or(text)
        .trim();
    if hex_part.len() == 64 && hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex_part.to_ascii_lowercase())
    } else {
        None
    }
}

fn compute_sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn sanitize_download_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("ProxyBridge-installer");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned.starts_with('.') {
        "ProxyBridge-installer".to_string()
    } else {
        cleaned
    }
}

/// 从 `InterceptSuite/ProxyBridge` 的 GitHub Releases 数组中筛选适配当前平台与架构的最新正式安装包。
///
/// 注意：上游按平台分别发布 Release Tag（如 `v4.3.0_Macos`、`v4.4.0_Windows`、`v4.2.0_Linux`），
/// 因此必须遍历完整 Release 列表而不能直接访问 `/releases/latest`。
pub fn select_latest_platform_release_asset(
    releases_json: &serde_json::Value,
    target_os: &str,
    target_arch: &str,
) -> anyhow::Result<ProxyBridgeReleaseAsset> {
    let releases = releases_json
        .as_array()
        .context("GitHub Releases 响应格式无效（预期为数组）")?;
    let os_norm = target_os.trim().to_ascii_lowercase();
    let arch_norm = target_arch.trim().to_ascii_lowercase();

    for rel in releases {
        if rel.get("draft").and_then(serde_json::Value::as_bool) == Some(true)
            || rel.get("prerelease").and_then(serde_json::Value::as_bool) == Some(true)
        {
            continue;
        }
        let tag_name = rel
            .get("tag_name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        let Some(assets) = rel.get("assets").and_then(serde_json::Value::as_array) else {
            continue;
        };

        let mut best_score = 0u8;
        let mut best_asset: Option<ProxyBridgeReleaseAsset> = None;

        for asset in assets {
            let name = asset
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .trim();
            let url = asset
                .get("browser_download_url")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .trim();
            if name.is_empty() || url.is_empty() {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".sha256") || lower.ends_with(".sig") || lower.ends_with(".asc") {
                continue;
            }

            let score = match os_norm.as_str() {
                "macos" | "darwin" => {
                    if lower.ends_with(".pkg") && lower.contains("universal") {
                        3
                    } else if lower.ends_with(".pkg") {
                        2
                    } else {
                        0
                    }
                }
                "windows" => {
                    if lower.ends_with(".exe") && lower.contains("setup") {
                        3
                    } else if lower.ends_with(".exe") {
                        2
                    } else {
                        0
                    }
                }
                "linux" => {
                    if !lower.ends_with(".tar.gz") {
                        0
                    } else {
                        let wants_arm = arch_norm.contains("arm64") || arch_norm.contains("aarch64");
                        let has_arm = lower.contains("arm64") || lower.contains("aarch64");
                        let has_x64 = lower.contains("x64")
                            || lower.contains("amd64")
                            || lower.contains("x86_64");
                        if (wants_arm && has_arm) || (!wants_arm && has_x64) {
                            3
                        } else if !has_arm && !has_x64 {
                            1
                        } else {
                            0
                        }
                    }
                }
                _ => 0,
            };

            if score > best_score {
                best_score = score;
                best_asset = Some(ProxyBridgeReleaseAsset {
                    tag_name: tag_name.to_string(),
                    asset_name: name.to_string(),
                    download_url: url.to_string(),
                    size_bytes: asset
                        .get("size")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0),
                    sha256_hex: parse_sha256_digest_hex(
                        asset.get("digest").and_then(serde_json::Value::as_str),
                    ),
                });
            }
        }

        if let Some(found) = best_asset {
            return Ok(found);
        }
    }

    bail!("未在 ProxyBridge 官方 Releases 中找到适配 {os_norm}/{arch_norm} 的安装包。")
}

fn build_proxy_bridge_download_client(
    proxy_spec: Option<&str>,
    timeout_secs: u64,
) -> anyhow::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout_secs.max(10)))
        .user_agent(format!("Swivox-Gemini-Plugin/{}", env!("CARGO_PKG_VERSION")));
    let effective = proxy_spec
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or_else(swivox_core::network_proxies::resolve_app_self_proxy_spec);
    match effective.as_deref() {
        Some(s) if s.eq_ignore_ascii_case("direct") => {
            builder = builder.no_proxy();
        }
        Some(url) => {
            if let Ok(px) = reqwest::Proxy::all(url) {
                builder = builder.proxy(px);
            }
        }
        None => {}
    }
    builder.build().context("初始化 ProxyBridge 下载客户端失败")
}

/// 查询最新官方 ProxyBridge Release，下载至插件数据目录并校验 SHA-256 完整性（支持复用本地已校验缓存）。
pub async fn download_and_verify_proxy_bridge_asset(
    proxy_spec: Option<&str>,
    target_os: &str,
    target_arch: &str,
) -> anyhow::Result<ProxyBridgeInstallOutcome> {
    let api_url = effective_releases_api_url();
    let is_local_test = api_url.starts_with("http://127.0.0.1") || api_url.starts_with("http://localhost");
    let client = build_proxy_bridge_download_client(
        if is_local_test { Some("direct") } else { proxy_spec },
        90,
    )?;

    let rel_resp = client
        .get(&api_url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .with_context(|| format!("拉取 ProxyBridge 官方发布列表失败（{api_url}）"))?;
    if !rel_resp.status().is_success() {
        bail!(
            "拉取 ProxyBridge 官方发布列表失败（HTTP {}）",
            rel_resp.status().as_u16()
        );
    }
    let releases_json: serde_json::Value = rel_resp
        .json()
        .await
        .context("解析 ProxyBridge Release 元数据 JSON 失败")?;
    let asset = select_latest_platform_release_asset(&releases_json, target_os, target_arch)?;

    let downloads_dir = proxy_bridge_downloads_dir();
    std::fs::create_dir_all(&downloads_dir)
        .with_context(|| format!("创建 ProxyBridge 下载目录失败: {}", downloads_dir.display()))?;
    let safe_name = sanitize_download_filename(&asset.asset_name);
    let local_path = downloads_dir.join(&safe_name);

    // 若本地已缓存同版本安装包且 SHA-256（或大小）校验通过，直接复用避免重复下载
    if local_path.is_file()
        && let Ok(existing_bytes) = std::fs::read(&local_path)
    {
        let cache_ok = match asset.sha256_hex.as_deref() {
            Some(expected) => compute_sha256_hex(&existing_bytes) == expected,
            None => {
                !existing_bytes.is_empty()
                    && (asset.size_bytes == 0 || existing_bytes.len() as u64 == asset.size_bytes)
            }
        };
        if cache_ok {
            return Ok(ProxyBridgeInstallOutcome {
                tag_name: asset.tag_name,
                asset_name: asset.asset_name,
                local_path: local_path.display().to_string(),
                sha256_verified: asset.sha256_hex.is_some(),
                reused_cache: true,
                installer_launched: false,
                installed_binary_path: None,
            });
        }
    }

    let mut dl_resp = client
        .get(&asset.download_url)
        .send()
        .await
        .with_context(|| format!("下载 ProxyBridge 安装包失败: {}", asset.asset_name))?;
    if !dl_resp.status().is_success() {
        bail!(
            "下载 ProxyBridge 安装包失败（HTTP {}）: {}",
            dl_resp.status().as_u16(),
            asset.asset_name
        );
    }
    if let Some(len) = dl_resp.content_length()
        && len > MAX_PROXY_BRIDGE_DOWNLOAD_BYTES as u64
    {
        bail!("下载的 ProxyBridge 安装包超过安全大小上限（64 MB）。");
    }
    let mut bytes = Vec::with_capacity(
        dl_resp
            .content_length()
            .and_then(|l| usize::try_from(l).ok())
            .unwrap_or(256 * 1024)
            .min(8 * 1024 * 1024),
    );
    while let Some(chunk) = dl_resp
        .chunk()
        .await
        .context("读取 ProxyBridge 安装包响应体失败")?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_PROXY_BRIDGE_DOWNLOAD_BYTES {
            bail!("下载的 ProxyBridge 安装包超过安全大小上限（64 MB）。");
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() {
        bail!("下载的 ProxyBridge 安装包为空。");
    }

    let sha256_verified = if let Some(expected) = asset.sha256_hex.as_deref() {
        let actual = compute_sha256_hex(&bytes);
        if actual != expected {
            bail!(
                "ProxyBridge 安装包 SHA-256 校验失败（预期 {}，实际 {}），已拒绝保存。",
                &expected[..12.min(expected.len())],
                &actual[..12.min(actual.len())]
            );
        }
        true
    } else {
        false
    };

    swivox_core::settings::atomic_write(&local_path, &bytes)
        .with_context(|| format!("保存 ProxyBridge 安装包失败: {}", local_path.display()))?;

    Ok(ProxyBridgeInstallOutcome {
        tag_name: asset.tag_name,
        asset_name: asset.asset_name,
        local_path: local_path.display().to_string(),
        sha256_verified,
        reused_cache: false,
        installer_launched: false,
        installed_binary_path: None,
    })
}

/// 一键下载最新官方 ProxyBridge 安装包并拉起系统原生安装向导（绝不调用 `sudo` 或脚本提权）：
/// - **macOS**：校验 SHA-256 后调用 `/usr/bin/open <pkg>` 打开 Apple 官方公证安装器；
/// - **Windows**：校验后拉起官方 `ProxyBridge-Setup-*.exe` 安装向导；
/// - **Linux**：安全解压 `ProxyBridge` 单文件至插件 `tools/` 目录并赋予执行权限。
pub async fn download_and_launch_proxy_bridge_installer(
    proxy_spec: Option<&str>,
) -> anyhow::Result<ProxyBridgeInstallOutcome> {
    let mut outcome = download_and_verify_proxy_bridge_asset(
        proxy_spec,
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
    .await?;

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let local_path = PathBuf::from(&outcome.local_path);

    #[cfg(target_os = "macos")]
    {
        let status = Command::new("/usr/bin/open")
            .arg(&local_path)
            .status()
            .with_context(|| format!("启动 macOS 安装器打开 {} 失败", local_path.display()))?;
        if !status.success() {
            bail!("无法打开 macOS 安装包：{}", local_path.display());
        }
        outcome.installer_launched = true;
    }

    #[cfg(target_os = "windows")]
    {
        Command::new("cmd")
            .args(["/C", "start", "", &outcome.local_path])
            .spawn()
            .with_context(|| format!("启动 Windows 安装向导失败: {}", local_path.display()))?;
        outcome.installer_launched = true;
    }

    #[cfg(target_os = "linux")]
    {
        let tools_dir = proxy_bridge_tools_dir();
        std::fs::create_dir_all(&tools_dir)
            .with_context(|| format!("创建 Linux 工具目录失败: {}", tools_dir.display()))?;
        let list_out = Command::new("tar")
            .args(["-tzf", &outcome.local_path])
            .output()
            .context("读取 ProxyBridge Linux 压缩包目录失败")?;
        if !list_out.status.success() {
            bail!("无法列出 ProxyBridge Linux 压缩包内容");
        }
        let entries_text = String::from_utf8_lossy(&list_out.stdout);
        let target_entry = entries_text
            .lines()
            .map(str::trim)
            .find(|line| {
                !line.is_empty()
                    && !line.starts_with('/')
                    && !line.contains("..")
                    && Path::new(line)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case("ProxyBridge"))
            })
            .context("Linux 压缩包中未找到 ProxyBridge 可执行文件")?
            .to_string();

        let extract_out = Command::new("tar")
            .args(["-xzOf", &outcome.local_path, &target_entry])
            .output()
            .context("解压 ProxyBridge 二进制失败")?;
        if !extract_out.status.success() || extract_out.stdout.is_empty() {
            bail!("解压 ProxyBridge 二进制失败");
        }
        let bin_path = tools_dir.join("ProxyBridge");
        swivox_core::settings::atomic_write(&bin_path, &extract_out.stdout)?;
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&bin_path, std::fs::Permissions::from_mode(0o755));
        outcome.installed_binary_path = Some(bin_path.display().to_string());
    }

    Ok(outcome)
}

/// 在 macOS 上一键打开「系统设置 → 登录项与扩展 / 隐私与安全性」，便于首次点击允许 ProxyBridge 系统扩展。
pub fn open_macos_system_extension_settings() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let first = Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.LoginItems-Settings.extension")
            .status();
        if first.is_ok_and(|s| s.success()) {
            return Ok(());
        }
        Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy")
            .spawn()
            .context("打开 macOS 系统设置失败")?;
        Ok(())
    }
    #[cfg(not(target_os = "macos"))]
    {
        bail!("仅 macOS 需要系统扩展授权设置。")
    }
}

/// 在系统默认浏览器打开 ProxyBridge 官方 GitHub Release 下载页。
pub fn open_proxy_bridge_releases_in_browser() -> anyhow::Result<()> {
    #[cfg(target_os = "macos")]
    {
        Command::new("/usr/bin/open")
            .arg(PROXY_BRIDGE_RELEASES_URL)
            .spawn()
            .context("打开 ProxyBridge 下载页失败")?;
    }
    #[cfg(target_os = "windows")]
    {
        Command::new("cmd")
            .args(["/C", "start", "", PROXY_BRIDGE_RELEASES_URL])
            .spawn()
            .context("打开 ProxyBridge 下载页失败")?;
    }
    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open")
            .arg(PROXY_BRIDGE_RELEASES_URL)
            .spawn()
            .context("打开 ProxyBridge 下载页失败")?;
    }
    Ok(())
}

/// 探测直连（模拟 `Gemini.app` 的 `CURLOPT_NOPROXY="*"` 行为）与经 Swivox 代理访问 `oauth2.googleapis.com` 的连通性。
#[derive(Debug, Clone)]
pub struct OAuthConnectivityProbe {
    pub direct_ok: bool,
    pub direct_detail: String,
    pub direct_detail_en: String,
    pub proxy_ok: Option<bool>,
    pub proxy_detail: Option<String>,
    pub proxy_detail_en: Option<String>,
}

pub async fn probe_gemini_oauth_connectivity(effective_proxy: Option<&str>) -> OAuthConnectivityProbe {
    const TARGET_URL: &str = "https://oauth2.googleapis.com/token";

    let direct_client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(4))
        .build();
    let (direct_ok, direct_detail, direct_detail_en) = match direct_client {
        Ok(cli) => match cli.head(TARGET_URL).send().await {
            Ok(resp) => {
                let code = resp.status().as_u16();
                (
                    true,
                    format!("直连/TUN 连通正常（HTTP {code}）"),
                    format!("Direct/TUN reachable (HTTP {code})"),
                )
            }
            Err(err) => (
                false,
                format!("直连超时/受阻（{}）", summarize_reqwest_err(&err)),
                format!("Direct blocked/timeout ({})", summarize_reqwest_err_en(&err)),
            ),
        },
        Err(err) => (
            false,
            format!("构建探测客户端失败: {err}"),
            format!("Failed to build probe client: {err}"),
        ),
    };

    let clean_proxy = effective_proxy
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("direct"));
    let (proxy_ok, proxy_detail, proxy_detail_en) = if let Some(px_url) = clean_proxy {
        let redacted_px = redact_proxy_url_for_display(px_url);
        match reqwest::Proxy::all(px_url).and_then(|px| {
            reqwest::Client::builder()
                .proxy(px)
                .timeout(Duration::from_secs(5))
                .build()
        }) {
            Ok(cli) => match cli.head(TARGET_URL).send().await {
                Ok(resp) => {
                    let code = resp.status().as_u16();
                    (
                        Some(true),
                        Some(format!("上游代理 {redacted_px} 连通正常（HTTP {code}）")),
                        Some(format!("Upstream proxy {redacted_px} reachable (HTTP {code})")),
                    )
                }
                Err(err) => (
                    Some(false),
                    Some(format!(
                        "上游代理 {redacted_px} 访问失败（{}）",
                        summarize_reqwest_err(&err)
                    )),
                    Some(format!(
                        "Upstream proxy {redacted_px} failed ({})",
                        summarize_reqwest_err_en(&err)
                    )),
                ),
            },
            Err(err) => (
                Some(false),
                Some(format!("代理配置无效: {err}")),
                Some(format!("Invalid proxy config: {err}")),
            ),
        }
    } else {
        (None, None, None)
    };

    OAuthConnectivityProbe {
        direct_ok,
        direct_detail,
        direct_detail_en,
        proxy_ok,
        proxy_detail,
        proxy_detail_en,
    }
}

fn summarize_reqwest_err_en(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "connection timed out".to_string()
    } else if err.is_connect() {
        "TCP/TLS connection refused or reset".to_string()
    } else {
        err.to_string()
    }
}

fn summarize_reqwest_err(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        "连接超时".to_string()
    } else if err.is_connect() {
        "TCP/TLS 连接被拒绝或重置".to_string()
    } else {
        err.to_string()
    }
}

/// Gemini 代理环境预检诊断结果（识别本地代理端口未监听，或 macOS 系统代理与 Swivox 为 Gemini 指定的代理端口冲突）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeminiProxyEnvironmentDiagnostic {
    pub warning_zh: String,
    pub warning_en: String,
    /// `true` 表示目标代理或系统代理本地端口不可达，极可能导致 `Gemini.app` 切号后卡加载/状态拉取失败。
    pub is_blocking: bool,
}

fn canonical_proxy_host_port(raw: &str) -> Option<(String, u16)> {
    let ep = parse_proxy_endpoint(raw).ok()?;
    let host = ep.host.trim().to_ascii_lowercase();
    let canon_host = if host == "localhost" || host == "::1" {
        "127.0.0.1".to_string()
    } else {
        host
    };
    Some((canon_host, ep.port))
}

fn is_loopback_proxy_host(host: &str) -> bool {
    matches!(
        host.trim().to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    )
}

fn probe_local_proxy_tcp_reachable(raw: &str) -> Option<bool> {
    let ep = parse_proxy_endpoint(raw).ok()?;
    if !is_loopback_proxy_host(&ep.host) {
        return None;
    }
    let addr: std::net::SocketAddr = if ep.host.eq_ignore_ascii_case("::1") {
        std::net::SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 1], ep.port))
    } else {
        std::net::SocketAddr::from(([127, 0, 0, 1], ep.port))
    };
    Some(std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok())
}

/// 纯逻辑版 Gemini 代理环境诊断（供生产调用与单元测试共用）。
pub fn diagnose_gemini_proxy_environment_with(
    effective_proxy: Option<&str>,
    macos_system_proxy: Option<&str>,
    effective_local_reachable: Option<bool>,
    system_local_reachable: Option<bool>,
) -> Option<GeminiProxyEnvironmentDiagnostic> {
    let clean_eff = effective_proxy
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && !s.eq_ignore_ascii_case("direct")
                && !s.eq_ignore_ascii_case("system (direct)")
        });

    // 1. Swivox 为 Gemini 选定的本地代理端口本身无法建立 TCP 连接
    if let Some(eff) = clean_eff
        && effective_local_reachable == Some(false)
    {
        let eff_disp = redact_proxy_url_for_display(eff);
        return Some(GeminiProxyEnvironmentDiagnostic {
            warning_zh: format!(
                "当前为 Gemini 配置的代理 {eff_disp} 无法连接（本地端口未监听或代理客户端已暂停），请先启动代理软件或切换可用代理节点。"
            ),
            warning_en: format!(
                "Configured Gemini proxy {eff_disp} is unreachable (local port closed or proxy paused); start your proxy client or pick a working node."
            ),
            is_blocking: true,
        });
    }

    // 2. macOS 系统全局代理与 Swivox 为 Gemini 指定的代理不一致（Gemini.app 内置 Swift/iRPC 会直连系统代理）
    if let Some(sys) = macos_system_proxy
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("direct"))
    {
        let sys_disp = redact_proxy_url_for_display(sys);
        let eff_hp = clean_eff.and_then(canonical_proxy_host_port);
        let sys_hp = canonical_proxy_host_port(sys);
        let differs = match (eff_hp, sys_hp) {
            (Some(a), Some(b)) => a != b,
            (None, Some(_)) => true,
            _ => false,
        };
        if differs {
            let eff_disp = clean_eff
                .map(redact_proxy_url_for_display)
                .unwrap_or_else(|| "直连 (direct)".to_string());
            let eff_disp_en = clean_eff
                .map(redact_proxy_url_for_display)
                .unwrap_or_else(|| "direct".to_string());
            if system_local_reachable == Some(false) {
                return Some(GeminiProxyEnvironmentDiagnostic {
                    warning_zh: format!(
                        "macOS 系统代理 {sys_disp} 当前无法连接，且与 Swivox 为 Gemini 指定的 {eff_disp} 不一致；Gemini.app 的 Swift/iRPC 网络层仍会直连系统代理，将导致切号后卡加载或拉取账号状态失败，请关闭系统代理或改为 {eff_disp}。"
                    ),
                    warning_en: format!(
                        "macOS system proxy {sys_disp} is unreachable and conflicts with Gemini's configured proxy {eff_disp_en}; Gemini.app's Swift/iRPC stack still follows the system proxy and will fail to load account status. Disable the system proxy or align it to {eff_disp_en}."
                    ),
                    is_blocking: true,
                });
            }
            return Some(GeminiProxyEnvironmentDiagnostic {
                warning_zh: format!(
                    "检测到 macOS 系统代理为 {sys_disp}，与 Swivox 为 Gemini 指定的 {eff_disp} 不一致；Gemini.app 的 Swift/iRPC 网络层仍会优先走系统代理，可能导致账号出口不一致或切号异常，建议关闭系统代理或保持两处端口一致。"
                ),
                warning_en: format!(
                    "macOS system proxy ({sys_disp}) differs from Gemini's configured proxy ({eff_disp_en}); Gemini.app's Swift/iRPC stack still routes through the system proxy. Disable the system proxy or align both ports."
                ),
                is_blocking: false,
            });
        } else if system_local_reachable == Some(false) {
            return Some(GeminiProxyEnvironmentDiagnostic {
                warning_zh: format!(
                    "macOS 系统代理 {sys_disp} 当前无法连接（本地端口未监听或代理软件已暂停），Gemini.app 启动/切号后将无法拉取账号状态，请先恢复系统代理。"
                ),
                warning_en: format!(
                    "macOS system proxy {sys_disp} is unreachable (local port closed or paused); Gemini.app will fail to load account status until the system proxy is restored."
                ),
                is_blocking: true,
            });
        }
    }

    None
}

/// 实时诊断当前宿主机代理环境（仅在非测试沙箱中探测 `scutil --proxy` 与本地回环端口连通性，耗时 <= 300ms）。
pub fn diagnose_gemini_proxy_environment(
    effective_proxy: Option<&str>,
) -> Option<GeminiProxyEnvironmentDiagnostic> {
    if crate::session_vault::is_in_test_sandbox() {
        return None;
    }
    let clean_eff = effective_proxy.map(str::trim).filter(|s| {
        !s.is_empty()
            && !s.eq_ignore_ascii_case("direct")
            && !s.eq_ignore_ascii_case("system (direct)")
    });
    let eff_reach = clean_eff.and_then(probe_local_proxy_tcp_reachable);
    #[cfg(target_os = "macos")]
    let sys_proxy = swivox_core::proxy::detect_system_proxy();
    #[cfg(not(target_os = "macos"))]
    let sys_proxy: Option<String> = None;

    let sys_reach = sys_proxy.as_deref().and_then(|sys| {
        if let (Some(eff), Some(a), Some(b)) = (
            clean_eff,
            clean_eff.and_then(canonical_proxy_host_port),
            canonical_proxy_host_port(sys),
        ) && a == b
            && eff_reach.is_some()
        {
            let _ = eff;
            return eff_reach;
        }
        probe_local_proxy_tcp_reachable(sys)
    });

    diagnose_gemini_proxy_environment_with(
        effective_proxy,
        sys_proxy.as_deref(),
        eff_reach,
        sys_reach,
    )
}

/// 清理插件数据目录中的 ProxyBridge 运行态与临时配置文件（卸载清理时调用）。
pub fn purge_proxy_bridge_artifacts() {
    let _ = stop_managed_proxy_bridge();
    for path in [
        proxy_bridge_state_path(),
        proxy_bridge_log_path(),
        proxy_bridge_profile_path(),
    ] {
        if path.is_file() {
            let _ = std::fs::remove_file(path);
        }
    }
    for dir in [proxy_bridge_downloads_dir(), proxy_bridge_tools_dir()] {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for entry in rd.flatten() {
                if entry.path().is_file() {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        let _ = std::fs::remove_dir(&dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarize_proxy_bridge_log_strips_nul_padding_and_control_chars() {
        let noisy = b"\0\0\0\0Starting ProxyBridge...\r\n\0\0ERROR: permission denied (CAP_BPF)\r\n\0\0";
        let (last_line, last_err, awaiting, ready) = summarize_proxy_bridge_log_bytes(noisy);
        assert_eq!(last_line.as_deref(), Some("ERROR: permission denied (CAP_BPF)"));
        assert_eq!(last_err.as_deref(), Some("ERROR: permission denied (CAP_BPF)"));
        assert!(!awaiting);
        assert!(!ready);

        let recovered = b"\0\0ERROR: transient\n\0Redirecting traffic via socks5://127.0.0.1:7890\r\n";
        let (last_line2, last_err2, awaiting2, ready2) = summarize_proxy_bridge_log_bytes(recovered);
        assert_eq!(
            last_line2.as_deref(),
            Some("Redirecting traffic via socks5://127.0.0.1:7890")
        );
        assert!(last_err2.is_none());
        assert!(!awaiting2);
        assert!(ready2);
    }

    #[test]
    fn parse_proxy_endpoint_redacts_credentials_in_errors() {
        let bad = "http://myuser:supersecret123@:7890";
        let err = parse_proxy_endpoint(bad).unwrap_err().to_string();
        assert!(
            !err.contains("supersecret123"),
            "credentials leaked in error: {err}"
        );
    }

    #[test]
    fn diagnose_proxy_environment_detects_macos_split_brain_and_dead_ports() {
        // 场景 1：Swivox 代理 7890 可达，但 macOS 系统代理 7891 已断开 -> 致命分裂告警
        let d1 = diagnose_gemini_proxy_environment_with(
            Some("http://127.0.0.1:7890"),
            Some("http://127.0.0.1:7891"),
            Some(true),
            Some(false),
        )
        .expect("should flag split-brain with unreachable system proxy");
        assert!(d1.is_blocking);
        assert!(d1.warning_zh.contains("7891") && d1.warning_zh.contains("7890"));

        // 场景 2：Swivox 代理与 macOS 系统代理同端口且均可达 -> 无告警
        assert!(
            diagnose_gemini_proxy_environment_with(
                Some("http://localhost:7890"),
                Some("http://127.0.0.1:7890"),
                Some(true),
                Some(true),
            )
            .is_none()
        );

        // 场景 3：Swivox 为 Gemini 配置的本地代理本身不可达 -> 阻塞告警
        let d3 = diagnose_gemini_proxy_environment_with(
            Some("http://127.0.0.1:7890"),
            None,
            Some(false),
            None,
        )
        .expect("should flag dead configured proxy");
        assert!(d3.is_blocking);
        assert!(d3.warning_zh.contains("7890"));

        // 场景 4：两处端口不同但均可达 -> 非阻塞提醒
        let d4 = diagnose_gemini_proxy_environment_with(
            Some("http://127.0.0.1:7890"),
            Some("http://127.0.0.1:7891"),
            Some(true),
            Some(true),
        )
        .expect("should warn on mismatched ports");
        assert!(!d4.is_blocking);
    }
}
