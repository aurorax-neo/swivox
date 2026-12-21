//! `/Applications/Gemini.app`（`com.google.GeminiMacOS`）应用包探测、内置 `Helpers/agy` 与 MCP Server 扫描及免 TUN 隔离代理进程启停。

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::time::Duration;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use url::Url;

pub const GEMINI_MACOS_BUNDLE_ID: &str = "com.google.GeminiMacOS";

thread_local! {
    static TEST_FORCE_STOPPED: std::cell::RefCell<Option<bool>> = const { std::cell::RefCell::new(None) };
}

#[doc(hidden)]
pub fn set_force_gemini_stopped_for_tests(stopped: Option<bool>) -> Option<bool> {
    TEST_FORCE_STOPPED.with(|slot| std::mem::replace(&mut *slot.borrow_mut(), stopped))
}

/// `/Applications/Gemini.app/Contents/Helpers/` 内置官方 MCP Server 二进制元数据。
pub const BUNDLED_HELPER_MCP_SPECS: &[(&str, &str, &str, &str)] = &[
    (
        "apple-apps",
        "apple_apps_mcp_server",
        "Apple 原生应用桥接（日历、备忘录、提醒事项、邮件等）",
        "Apple Native Apps Bridge (Calendar, Notes, Reminders, Mail)",
    ),
    (
        "git",
        "git_mcp_server",
        "Git 本地仓库状态、差异审查与分支操作",
        "Git Repository Status, Diff & Branch Operations",
    ),
    (
        "obsidian",
        "obsidian_mcp_server",
        "Obsidian 本地知识库笔记检索与读写",
        "Obsidian Local Vault Search & Read/Write",
    ),
    (
        "blender",
        "blender_mcp_server",
        "Blender 3D 场景构建与建模控制",
        "Blender 3D Scene & Modeling Control",
    ),
    (
        "autodesk",
        "autodesk_mcp_server",
        "Autodesk CAD / 工程建模工具桥接",
        "Autodesk CAD & Modeling Bridge",
    ),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundledMcpHelper {
    pub preset_id: String,
    pub binary_name: String,
    pub binary_path: String,
    pub description_zh: String,
    pub description_en: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiAppInstallation {
    pub found: bool,
    pub running: bool,
    pub code_mode_agy_running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy_helper_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy_pid: Option<u32>,
    #[serde(default)]
    pub bundled_mcp_helpers: Vec<BundledMcpHelper>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiLaunchOutcome {
    pub bundle_path: String,
    pub executable_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_applied: Option<String>,
    pub restarted: bool,
    #[serde(default)]
    pub account_injected: bool,
    #[serde(default)]
    pub proxy_bridge_active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_bridge_note: Option<String>,
}

fn extract_plist_string_key(raw: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let idx = raw.find(&needle)?;
    let rest = &raw[idx + needle.len()..];
    let s_start = rest.find("<string>")?;
    let after_start = &rest[s_start + "<string>".len()..];
    let s_end = after_start.find("</string>")?;
    let val = after_start[..s_end].trim();
    (!val.is_empty()).then(|| val.to_string())
}

fn normalize_bundle_and_executable(candidate: &Path) -> Option<(PathBuf, PathBuf)> {
    if candidate.is_dir() && candidate.extension().is_some_and(|e| e == "app") {
        let exe = candidate.join("Contents/MacOS/Gemini");
        if exe.is_file() {
            return Some((candidate.to_path_buf(), exe));
        }
    }
    if candidate.is_file() {
        let mut cur = candidate.parent();
        while let Some(dir) = cur {
            if dir.extension().is_some_and(|e| e == "app") {
                return Some((dir.to_path_buf(), candidate.to_path_buf()));
            }
            cur = dir.parent();
        }
    }
    None
}

/// 解析单个 `Gemini.app` 包目录结构（纯文件系统解析，供运行时探测与单元测试复用）。
pub fn inspect_gemini_bundle_at(candidate: &Path) -> Option<GeminiAppInstallation> {
    let (bundle, exe) = normalize_bundle_and_executable(candidate)?;
    let plist_path = bundle.join("Contents/Info.plist");
    let plist_raw = std::fs::read_to_string(&plist_path).unwrap_or_default();
    let bundle_id = extract_plist_string_key(&plist_raw, "CFBundleIdentifier");
    let version = extract_plist_string_key(&plist_raw, "CFBundleShortVersionString")
        .or_else(|| extract_plist_string_key(&plist_raw, "CFBundleVersion"));

    let helpers_dir = bundle.join("Contents/Helpers");
    let agy_helper = helpers_dir.join("agy");
    let agy_helper_path = agy_helper.is_file().then(|| agy_helper.display().to_string());

    let mut bundled_mcp_helpers = Vec::new();
    for (preset_id, bin_name, desc_zh, desc_en) in BUNDLED_HELPER_MCP_SPECS {
        let bin_path = helpers_dir.join(bin_name);
        if bin_path.is_file() {
            bundled_mcp_helpers.push(BundledMcpHelper {
                preset_id: (*preset_id).to_string(),
                binary_name: (*bin_name).to_string(),
                binary_path: bin_path.display().to_string(),
                description_zh: (*desc_zh).to_string(),
                description_en: (*desc_en).to_string(),
            });
        }
    }

    Some(GeminiAppInstallation {
        found: true,
        running: false,
        code_mode_agy_running: false,
        bundle_path: Some(bundle.display().to_string()),
        executable_path: Some(exe.display().to_string()),
        agy_helper_path,
        bundle_id,
        version,
        pid: None,
        agy_pid: None,
        bundled_mcp_helpers,
    })
}

fn candidate_gemini_bundle_paths(custom_app_path: Option<&str>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(custom) = custom_app_path.map(str::trim).filter(|s| !s.is_empty()) {
        out.push(PathBuf::from(custom));
    }
    out.push(PathBuf::from("/Applications/Gemini.app"));
    if let Some(base) = directories::BaseDirs::new() {
        out.push(base.home_dir().join("Applications/Gemini.app"));
    }
    out
}

/// 扫描当前正在运行的 `Gemini.app` 主进程 PID 与其拉起的内置 `Contents/Helpers/agy` Code Mode PID。
pub fn detect_running_gemini_pids(expected_bundle: Option<&str>) -> (Vec<u32>, Vec<u32>) {
    if TEST_FORCE_STOPPED.with(|slot| *slot.borrow()) == Some(true) {
        return (Vec::new(), Vec::new());
    }
    #[cfg(unix)]
    {
        let Ok(out) = Command::new("ps")
            .args(["-axo", "pid=,state=,args="])
            .output()
        else {
            return (Vec::new(), Vec::new());
        };
        if !out.status.success() {
            return (Vec::new(), Vec::new());
        }
        let self_pid = std::process::id();
        let text = String::from_utf8_lossy(&out.stdout);
        let mut main_pids = Vec::new();
        let mut agy_pids = Vec::new();

        let bundle_prefix = expected_bundle
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("/Gemini.app");

        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.splitn(3, char::is_whitespace);
            let Some(pid_str) = parts.next() else {
                continue;
            };
            let Ok(pid) = pid_str.trim().parse::<u32>() else {
                continue;
            };
            if pid == self_pid {
                continue;
            }
            let rest = parts.collect::<Vec<_>>().join(" ");
            let rest_trimmed = rest.trim_start();
            let mut state_and_args = rest_trimmed.splitn(2, char::is_whitespace);
            let state = state_and_args.next().unwrap_or("").trim();
            if state.starts_with('Z') {
                continue;
            }
            let args = state_and_args.next().unwrap_or("").trim();
            if args.contains("Contents/MacOS/Gemini")
                && (args.contains(bundle_prefix) || args.contains("/Gemini.app/Contents/MacOS/Gemini"))
                && !args.contains("GeminiAppLauncher.app")
            {
                main_pids.push(pid);
            } else if args.contains("/Gemini.app/Contents/Helpers/agy")
                || (args.contains("Contents/Helpers/agy") && args.contains(bundle_prefix))
            {
                agy_pids.push(pid);
            }
        }
        (main_pids, agy_pids)
    }
    #[cfg(not(unix))]
    {
        let _ = expected_bundle;
        (Vec::new(), Vec::new())
    }
}

/// 探测本机 `/Applications/Gemini.app` 安装信息、内置 `agy` + 5 个官方 MCP Server 与实时进程状态。
pub fn discover_gemini_installation(custom_app_path: Option<&str>) -> GeminiAppInstallation {
    for cand in candidate_gemini_bundle_paths(custom_app_path) {
        if let Some(mut info) = inspect_gemini_bundle_at(&cand) {
            let (main_pids, agy_pids) = detect_running_gemini_pids(info.bundle_path.as_deref());
            info.running = !main_pids.is_empty();
            info.code_mode_agy_running = !agy_pids.is_empty();
            info.pid = main_pids.first().copied();
            info.agy_pid = agy_pids.first().copied();
            return info;
        }
    }

    let (main_pids, agy_pids) = detect_running_gemini_pids(None);
    GeminiAppInstallation {
        found: false,
        running: !main_pids.is_empty(),
        code_mode_agy_running: !agy_pids.is_empty(),
        pid: main_pids.first().copied(),
        agy_pid: agy_pids.first().copied(),
        ..Default::default()
    }
}

pub fn validate_proxy_url(raw: &str) -> anyhow::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("代理地址不能为空");
    }
    if trimmed.eq_ignore_ascii_case("direct") {
        return Ok("direct".to_string());
    }
    let redacted = crate::proxy_bridge::redact_proxy_url_for_display(trimmed);
    let parsed = Url::parse(trimmed).with_context(|| format!("代理 URL 格式无效: {redacted}"))?;
    match parsed.scheme() {
        "http" | "https" | "socks5" | "socks5h" => {}
        other => bail!("不支持的代理协议 `{other}`（支持 http / https / socks5 / socks5h）"),
    }
    if parsed.host_str().unwrap_or("").is_empty() {
        bail!("代理 URL 缺少主机名: {redacted}");
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

/// 解析启动 `Gemini.app` 时生效的代理规格（账号独立代理 > 插件自定义启动代理 > 全局代理池 `gemini_app` 槽位）。
pub fn resolve_gemini_launch_proxy(
    launch_proxy_mode: &str,
    launch_proxy_url: &str,
    account_proxy_spec: Option<&str>,
) -> anyhow::Result<Option<String>> {
    if let Some(acc_spec) = account_proxy_spec.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(Some(validate_proxy_url(acc_spec)?));
    }
    let trimmed_mode = launch_proxy_mode.trim();
    match trimmed_mode.to_ascii_lowercase().as_str() {
        "direct" => Ok(Some("direct".to_string())),
        "custom" => {
            let trimmed = launch_proxy_url.trim();
            if trimmed.is_empty() {
                bail!("已选择自定义启动代理，但尚未填写代理地址。");
            }
            Ok(Some(validate_proxy_url(trimmed)?))
        }
        _ if trimmed_mode.starts_with("node:") => {
            let cfg = swivox_core::network_proxies::load_network_proxy_config();
            if let Some(node) = cfg.find_node(trimmed_mode) {
                return Ok(Some(validate_proxy_url(&node.url)?));
            }
            Ok(swivox_core::network_proxies::resolve_client_proxy_spec(
                "gemini_app",
            ))
        }
        _ => Ok(swivox_core::network_proxies::resolve_client_proxy_spec(
            "gemini_app",
        )),
    }
}

/// 扫描当前正在运行的 `GeminiAppLauncher.app` 菜单栏守护辅助进程 PID。
pub fn detect_running_gemini_launcher_pids(expected_bundle: Option<&str>) -> Vec<u32> {
    if TEST_FORCE_STOPPED.with(|slot| *slot.borrow()) == Some(true) {
        return Vec::new();
    }
    #[cfg(unix)]
    {
        let Ok(out) = Command::new("ps")
            .args(["-axo", "pid=,state=,args="])
            .output()
        else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        let self_pid = std::process::id();
        let text = String::from_utf8_lossy(&out.stdout);
        let bundle_prefix = expected_bundle
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("/Gemini.app");
        let mut pids = Vec::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.splitn(2, char::is_whitespace);
            let Some(Ok(pid)) = parts.next().map(|s| s.trim().parse::<u32>()) else {
                continue;
            };
            if pid == self_pid {
                continue;
            }
            let rest = parts.next().unwrap_or("").trim_start();
            let mut state_and_args = rest.splitn(2, char::is_whitespace);
            let state = state_and_args.next().unwrap_or("").trim();
            if state.starts_with('Z') {
                continue;
            }
            let args = state_and_args.next().unwrap_or("").trim();
            if args.contains("GeminiAppLauncher.app/Contents/MacOS/GeminiAppLauncher")
                && (args.contains(bundle_prefix) || args.contains("/Gemini.app/Contents/Helpers/"))
            {
                pids.push(pid);
            }
        }
        pids
    }
    #[cfg(not(unix))]
    {
        let _ = expected_bundle;
        Vec::new()
    }
}

/// 优雅停止正在运行的 `Gemini.app`、菜单栏 `GeminiAppLauncher.app` 及其内置 `Helpers/agy` Code Mode 子进程。
pub fn stop_gemini_app(custom_app_path: Option<&str>) -> anyhow::Result<usize> {
    let info = discover_gemini_installation(custom_app_path);
    let (main_pids, agy_pids) = detect_running_gemini_pids(info.bundle_path.as_deref());
    let launcher_pids = detect_running_gemini_launcher_pids(info.bundle_path.as_deref());
    let mut all_pids = main_pids;
    for pid in agy_pids.into_iter().chain(launcher_pids) {
        if !all_pids.contains(&pid) {
            all_pids.push(pid);
        }
    }
    if all_pids.is_empty() {
        return Ok(0);
    }

    #[cfg(unix)]
    {
        for pid in &all_pids {
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .status();
        }
        for _ in 0..15 {
            std::thread::sleep(Duration::from_millis(200));
            let (still_main, still_agy) = detect_running_gemini_pids(info.bundle_path.as_deref());
            let still_launcher = detect_running_gemini_launcher_pids(info.bundle_path.as_deref());
            if still_main.is_empty() && still_agy.is_empty() && still_launcher.is_empty() {
                return Ok(all_pids.len());
            }
        }
        let (still_main, still_agy) = detect_running_gemini_pids(info.bundle_path.as_deref());
        let still_launcher = detect_running_gemini_launcher_pids(info.bundle_path.as_deref());
        for pid in still_main.into_iter().chain(still_agy).chain(still_launcher) {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        }
        // 等待 SIGKILL 进程彻底退出进程表，防止后续切号写盘与正在退出的客户端产生竞态
        for _ in 0..10 {
            std::thread::sleep(Duration::from_millis(100));
            let (left_main, left_agy) = detect_running_gemini_pids(info.bundle_path.as_deref());
            let left_launcher = detect_running_gemini_launcher_pids(info.bundle_path.as_deref());
            if left_main.is_empty() && left_agy.is_empty() && left_launcher.is_empty() {
                break;
            }
        }
    }

    Ok(all_pids.len())
}

/// 生成传给 `/Applications/Gemini.app/Contents/MacOS/Gemini` 的直接命令行参数。
///
/// 注意：正式发行的 `PROD` 版 `Gemini.app`（`channel=PROD`）严禁通过命令行传入 `--refresh_token=`，
/// 否则会触发内部 `argo_lib.cc:121` 断言 `"Encryption cannot be disabled in PROD builds"` 并调用 `abort()` 崩溃退出。
pub fn build_gemini_launch_args(_active_refresh_token: Option<&str>) -> Vec<String> {
    Vec::new()
}

/// 构造 macOS `/usr/bin/open -a <Gemini.app>` 的 LaunchServices 启动参数与进程级免 TUN 代理环境变量。
///
/// 通过 LaunchServices 启动可确保 `Gemini.app` 运行在自身前台应用 Coalition 下（而非后台子进程），
/// 同时把 `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY` 干净透传给主程序与内置 `Helpers/agy`。
pub fn build_macos_open_gemini_args(
    bundle_path: &str,
    normalized_proxy: Option<&str>,
) -> Vec<String> {
    let mut args = vec!["-a".to_string(), bundle_path.to_string()];
    match normalized_proxy {
        Some("direct") => {
            for key in [
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "http_proxy",
                "https_proxy",
                "all_proxy",
            ] {
                args.push("--env".to_string());
                args.push(format!("{key}="));
            }
            for key in ["NO_PROXY", "no_proxy"] {
                args.push("--env".to_string());
                args.push(format!("{key}=*"));
            }
        }
        Some(url) => {
            for key in [
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "http_proxy",
                "https_proxy",
                "all_proxy",
            ] {
                args.push("--env".to_string());
                args.push(format!("{key}={url}"));
            }
            let bypass = "127.0.0.1,localhost,::1";
            for key in ["NO_PROXY", "no_proxy"] {
                args.push("--env".to_string());
                args.push(format!("{key}={bypass}"));
            }
        }
        None => {}
    }
    // 传入官方 AppDelegate 支持的 `--full` 参数，确保主对话/登录窗口在前台完整展开（而非仅驻留状态栏 minichat）
    args.push("--args".to_string());
    args.push("--full".to_string());
    args
}

/// 免 TUN 隔离代理启动（或重启）`/Applications/Gemini.app`。
///
/// 在 macOS 上优先通过 `/usr/bin/open -a <bundle> --env ...` 由 LaunchServices 前台拉起，
/// 向 `Gemini.app` 与其派生的 `Contents/Helpers/agy` 注入进程级代理环境，不污染系统全局代理，
/// 且绝不向 `PROD` 构建注入会导致 `SIGABRT` 的测试期命令行参数。
pub fn launch_gemini_app(
    custom_app_path: Option<&str>,
    proxy_spec: Option<&str>,
    _active_refresh_token: Option<&str>,
    restart_if_running: bool,
) -> anyhow::Result<GeminiLaunchOutcome> {
    let info = discover_gemini_installation(custom_app_path);
    if !info.found {
        bail!("未检测到 /Applications/Gemini.app，请确认已安装 Google Gemini macOS 客户端或在「Gemini 增强」中指定 .app 路径。");
    }
    let bundle_path = info
        .bundle_path
        .clone()
        .context("Gemini.app 包路径缺失")?;
    let exe_path = info
        .executable_path
        .clone()
        .context("Gemini.app 可执行文件路径缺失")?;

    let mut restarted = false;
    if info.running {
        if restart_if_running {
            let _ = stop_gemini_app(custom_app_path)?;
            restarted = true;
        } else {
            #[cfg(target_os = "macos")]
            if Path::new("/usr/bin/open").is_file() && Path::new(&bundle_path).is_dir() {
                let _ = Command::new("/usr/bin/open")
                    .args(["-a", &bundle_path])
                    .stdin(Stdio::null())
                    .output();
            }
            return Ok(GeminiLaunchOutcome {
                bundle_path,
                executable_path: exe_path,
                proxy_applied: proxy_spec.map(ToString::to_string),
                restarted: false,
                account_injected: false,
                proxy_bridge_active: false,
                proxy_bridge_note: None,
            });
        }
    }

    let normalized_proxy = match proxy_spec.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(validate_proxy_url(raw)?),
        None => None,
    };

    #[cfg(target_os = "macos")]
    if Path::new("/usr/bin/open").is_file() && Path::new(&bundle_path).is_dir() {
        let open_args = build_macos_open_gemini_args(&bundle_path, normalized_proxy.as_deref());
        let output = Command::new("/usr/bin/open")
            .args(&open_args)
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("调用 LaunchServices 启动 Gemini.app 失败: {bundle_path}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            bail!("启动 Gemini.app 失败 ({}): {stderr}", output.status);
        }
        return Ok(GeminiLaunchOutcome {
            bundle_path,
            executable_path: exe_path,
            proxy_applied: normalized_proxy,
            restarted,
            account_injected: false,
            proxy_bridge_active: false,
            proxy_bridge_note: None,
        });
    }

    #[cfg(target_os = "macos")]
    {
        let mut cmd = swivox_core::macos_spawn::DisclaimedCommand::new(&exe_path);
        cmd.arg("--full")
            .stdin(swivox_core::macos_spawn::DisclaimedStdio::Null)
            .stdout(swivox_core::macos_spawn::DisclaimedStdio::Null)
            .stderr(swivox_core::macos_spawn::DisclaimedStdio::Null);

        match normalized_proxy.as_deref() {
            Some("direct") => {
                for key in [
                    "HTTP_PROXY",
                    "HTTPS_PROXY",
                    "ALL_PROXY",
                    "http_proxy",
                    "https_proxy",
                    "all_proxy",
                ] {
                    cmd.env_remove(key);
                }
                cmd.env("NO_PROXY", "*").env("no_proxy", "*");
            }
            Some(url) => {
                for key in [
                    "HTTP_PROXY",
                    "HTTPS_PROXY",
                    "ALL_PROXY",
                    "http_proxy",
                    "https_proxy",
                    "all_proxy",
                ] {
                    cmd.env(key, url);
                }
                let bypass = "127.0.0.1,localhost,::1";
                cmd.env("NO_PROXY", bypass).env("no_proxy", bypass);
            }
            None => {}
        }

        let child = cmd
            .spawn()
            .with_context(|| format!("启动 Gemini.app 失败: {exe_path}"))?;
        swivox_core::macos_spawn::spawn_detached_reaper(child);
    }

    #[cfg(not(target_os = "macos"))]
    {
        let mut cmd = Command::new(&exe_path);
        cmd.arg("--full")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        match normalized_proxy.as_deref() {
            Some("direct") => {
                for key in [
                    "HTTP_PROXY",
                    "HTTPS_PROXY",
                    "ALL_PROXY",
                    "http_proxy",
                    "https_proxy",
                    "all_proxy",
                ] {
                    cmd.env_remove(key);
                }
                cmd.env("NO_PROXY", "*").env("no_proxy", "*");
            }
            Some(url) => {
                for key in [
                    "HTTP_PROXY",
                    "HTTPS_PROXY",
                    "ALL_PROXY",
                    "http_proxy",
                    "https_proxy",
                    "all_proxy",
                ] {
                    cmd.env(key, url);
                }
                let bypass = "127.0.0.1,localhost,::1";
                cmd.env("NO_PROXY", bypass).env("no_proxy", bypass);
            }
            None => {}
        }

        let child = cmd
            .spawn()
            .with_context(|| format!("启动 Gemini.app 失败: {exe_path}"))?;
        #[cfg(unix)]
        {
            let _ = std::thread::Builder::new()
                .name("swivox-gemini-reaper".to_string())
                .spawn(move || {
                    let mut c = child;
                    let _ = c.wait();
                });
        }
        #[cfg(not(unix))]
        let _ = child;
    }

    Ok(GeminiLaunchOutcome {
        bundle_path,
        executable_path: exe_path,
        proxy_applied: normalized_proxy,
        restarted,
        account_injected: false,
        proxy_bridge_active: false,
        proxy_bridge_note: None,
    })
}
