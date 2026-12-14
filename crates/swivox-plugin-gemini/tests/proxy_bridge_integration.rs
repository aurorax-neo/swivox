use std::path::Path;

use sha2::{Digest, Sha256};
use swivox_plugin_gemini::format_effective_gemini_target_proxy;
use swivox_plugin_gemini::proxy_bridge::{
    BUNDLED_PROXY_BRIDGE_META_FILE, BUNDLED_PROXY_BRIDGE_REL_DIR, BUNDLED_WINDOWS_REQUIRED_FILES,
    ProxyBridgeStartOutcome, ProxyBridgeStatus, build_macos_gemini_process_pattern,
    build_macos_pbprofile_json, build_macos_proxy_bridge_cli_args,
    build_win_linux_pbprofile_json, discover_bundled_proxy_bridge_for_os,
    download_and_verify_proxy_bridge_asset, ensure_proxy_bridge_for_gemini,
    inspect_proxy_bridge_status, parse_proxy_endpoint, proxy_bridge_profile_path,
    proxy_bridge_spawn_working_dir, redact_proxy_url_for_display,
    resolve_bundled_proxy_bridge_dir_from, select_latest_platform_release_asset,
    set_proxy_bridge_binary_for_tests, set_proxy_bridge_gui_running_for_tests,
    set_proxy_bridge_releases_api_url_for_tests, set_proxy_bridge_runtime_dir_for_tests,
    stop_managed_proxy_bridge, windows_tasklist_matches_proxy_bridge,
};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn parses_http_and_socks5_proxy_endpoints_with_auth_and_rejects_direct() {
    let http = parse_proxy_endpoint("http://127.0.0.1:7890").expect("http endpoint");
    assert_eq!(http.kind, "http");
    assert_eq!(http.host, "127.0.0.1");
    assert_eq!(http.port, 7890);
    assert_eq!(http.username, None);
    assert_eq!(http.redacted_display, "http://127.0.0.1:7890");

    let socks =
        parse_proxy_endpoint("socks5h://alice%40mail:p%3Ass@127.0.0.1:7891").expect("socks5h");
    assert_eq!(socks.kind, "socks5");
    assert_eq!(socks.host, "127.0.0.1");
    assert_eq!(socks.port, 7891);
    assert_eq!(socks.username.as_deref(), Some("alice@mail"));
    assert_eq!(socks.password.as_deref(), Some("p:ss"));
    assert_eq!(socks.redacted_display, "socks5://127.0.0.1:7891");

    assert!(parse_proxy_endpoint("direct").is_err());
    assert!(parse_proxy_endpoint("").is_err());
    assert!(parse_proxy_endpoint("ftp://127.0.0.1:21").is_err());
}

#[test]
fn generates_upstream_compliant_macos_and_win_linux_pbprofiles() {
    let ep = parse_proxy_endpoint("socks5://user:secret@127.0.0.1:7890").unwrap();

    let mac_json = build_macos_pbprofile_json(&ep, Some("/Applications/Gemini.app"), true);
    assert_eq!(mac_json["name"], "swivox-gemini");
    assert_eq!(mac_json["dnsEnabled"], true);
    assert_eq!(mac_json["defaultProxyId"], "swivox-gemini-proxy");
    assert_eq!(mac_json["proxyConfigs"][0]["type"], "socks5");
    assert_eq!(mac_json["proxyConfigs"][0]["host"], "127.0.0.1");
    assert_eq!(mac_json["proxyConfigs"][0]["port"], 7890);
    assert_eq!(mac_json["proxyConfigs"][0]["sendDomain"], true);
    assert_eq!(mac_json["proxyConfigs"][0]["username"], "user");
    assert_eq!(mac_json["proxyConfigs"][0]["password"], "secret");
    let proc_names = mac_json["proxyRules"][0]["processNames"].as_str().unwrap();
    assert!(proc_names.contains("com.google.GeminiMacOS"));
    assert!(proc_names.contains("/Applications/Gemini.app/*"));
    assert_eq!(mac_json["proxyRules"][0]["protocol"], "BOTH");
    assert_eq!(mac_json["proxyRules"][0]["includeLocalhost"], false);
    assert_eq!(mac_json["proxyRules"][0]["action"], "swivox-gemini-proxy");

    let win_json = build_win_linux_pbprofile_json(&ep, Some("C:\\Apps\\CustomGemini.exe"), true);
    assert_eq!(win_json["LocalhostViaProxy"], false);
    assert_eq!(win_json["DefaultProxyConfigId"], 1);
    assert_eq!(win_json["ProxyConfigs"][0]["Type"], "SOCKS5");
    // Windows CLI jstr("Port") 要求端口必须序列化为字符串
    assert_eq!(win_json["ProxyConfigs"][0]["Port"], "7890");
    assert_eq!(win_json["ProxyConfigs"][0]["SendDomainToProxy"], true);
    let win_proc = win_json["ProxyRules"][0]["ProcessName"].as_str().unwrap();
    assert!(win_proc.contains("Gemini.exe"));
    assert_eq!(win_json["ProxyRules"][0]["Action"], "PROXY");
    assert_eq!(win_json["ProxyRules"][0]["LocalhostViaProxy"], false);

    let safe_pattern = build_macos_gemini_process_pattern(Some("/tmp/bad;path*.app"));
    assert_eq!(safe_pattern, "com.google.GeminiMacOS");

    // HTTP 上游代理不支持 UDP，必须下发 TCP 规则消除 ProxyBridge 的 UDP ERROR 告警
    let http_ep = parse_proxy_endpoint("http://127.0.0.1:7890").unwrap();
    let mac_http = build_macos_pbprofile_json(&http_ep, Some("/Applications/Gemini.app"), true);
    assert_eq!(mac_http["proxyRules"][0]["protocol"], "TCP");
    let win_http = build_win_linux_pbprofile_json(&http_ep, None, true);
    assert_eq!(win_http["ProxyRules"][0]["Protocol"], "TCP");
}

#[cfg(unix)]
#[test]
fn manages_stub_proxy_bridge_lifecycle_reuse_reload_conflict_and_stop() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    std::fs::create_dir_all(&runtime_dir).unwrap();

    let captured_stdin = tmp.path().join("captured_profile.json");
    let stub_bin = tmp.path().join("fake-proxybridge.sh");
    let script = format!(
        r#"#!/bin/sh
trap 'echo "Rules cleared, tunnel stopped."; exit 0' TERM INT
cat > "{captured}"
echo "ProxyBridge CLI test-stub"
echo "Extension: active"
echo "Profile \"swivox-gemini\": 1 proxies, 1 rules applied"
echo "Redirecting traffic. Press Ctrl+C to stop."
while true; do
  sleep 1
done
"#,
        captured = captured_stdin.display()
    );
    std::fs::write(&stub_bin, script).unwrap();
    std::fs::set_permissions(&stub_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let prev_bin = set_proxy_bridge_binary_for_tests(Some(stub_bin.clone()));
    let prev_dir = set_proxy_bridge_runtime_dir_for_tests(Some(runtime_dir.clone()));
    let prev_gui = set_proxy_bridge_gui_running_for_tests(Some(false));

    // 1. 首次启动：应当读入配置、进入运行态并写出 swivox-gemini.pbprofile
    let first = ensure_proxy_bridge_for_gemini(
        "auto",
        Some("http://127.0.0.1:7890"),
        Some("/Applications/Gemini.app"),
        true,
        false,
    )
    .expect("first start should succeed");
    let first_pid = match first {
        ProxyBridgeStartOutcome::Running {
            pid,
            reused_existing,
            redacted_proxy,
        } => {
            assert!(!reused_existing);
            assert_eq!(redacted_proxy, "http://127.0.0.1:7890");
            pid
        }
        other => panic!("expected Running, got {other:?}"),
    };

    let status = inspect_proxy_bridge_status();
    assert!(status.installed);
    assert!(status.managed_running);
    assert_eq!(status.managed_pid, Some(first_pid));
    assert_eq!(
        status.active_proxy_display.as_deref(),
        Some("http://127.0.0.1:7890")
    );
    assert!(proxy_bridge_profile_path().is_file());

    // macOS 路径下通过 stdin 管道喂入 JSON，验证 stub 真实收到有效配置
    #[cfg(target_os = "macos")]
    {
        let piped: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&captured_stdin).unwrap()).unwrap();
        assert_eq!(piped["proxyConfigs"][0]["port"], 7890);
        assert_eq!(piped["dnsEnabled"], true);
    }

    // 2. 相同配置再次调用：应直接复用现有 PID 不抖动隧道
    let second = ensure_proxy_bridge_for_gemini(
        "auto",
        Some("http://127.0.0.1:7890"),
        Some("/Applications/Gemini.app"),
        true,
        false,
    )
    .expect("reuse should succeed");
    assert_eq!(
        second,
        ProxyBridgeStartOutcome::Running {
            pid: first_pid,
            reused_existing: true,
            redacted_proxy: "http://127.0.0.1:7890".to_string(),
        }
    );

    // 3. 切号更换代理节点：应优雅停掉旧进程并用新节点重启
    let third = ensure_proxy_bridge_for_gemini(
        "auto",
        Some("socks5://127.0.0.1:7891"),
        Some("/Applications/Gemini.app"),
        true,
        false,
    )
    .expect("switch proxy should succeed");
    let second_pid = match third {
        ProxyBridgeStartOutcome::Running {
            pid,
            reused_existing,
            redacted_proxy,
        } => {
            assert!(!reused_existing);
            assert_ne!(pid, first_pid);
            assert_eq!(redacted_proxy, "socks5://127.0.0.1:7891");
            pid
        }
        other => panic!("expected Running with new pid, got {other:?}"),
    };
    assert_eq!(inspect_proxy_bridge_status().managed_pid, Some(second_pid));

    // 4. 优雅停止：应发送 SIGTERM 回收子进程并清理运行态
    assert!(stop_managed_proxy_bridge().expect("stop should succeed"));
    let after_stop = inspect_proxy_bridge_status();
    assert!(!after_stop.managed_running);
    assert_eq!(after_stop.managed_pid, None);

    // 5. GUI 冲突检测：当检测到 ProxyBridge GUI 运行中时应明确报错提示退出 GUI
    set_proxy_bridge_gui_running_for_tests(Some(true));
    let conflict = ensure_proxy_bridge_for_gemini(
        "enabled",
        Some("http://127.0.0.1:7890"),
        Some("/Applications/Gemini.app"),
        true,
        false,
    );
    assert!(conflict.is_err());
    assert!(conflict.unwrap_err().to_string().contains("ProxyBridge 桌面窗口正在运行"));

    // 6. 直连或禁用模式应跳过启动
    set_proxy_bridge_gui_running_for_tests(Some(false));
    assert_eq!(
        ensure_proxy_bridge_for_gemini("auto", Some("direct"), None, true, false).unwrap(),
        ProxyBridgeStartOutcome::SkippedDirect
    );
    assert_eq!(
        ensure_proxy_bridge_for_gemini("disabled", Some("http://127.0.0.1:7890"), None, true, false)
            .unwrap(),
        ProxyBridgeStartOutcome::Disabled
    );

    set_proxy_bridge_gui_running_for_tests(prev_gui);
    set_proxy_bridge_runtime_dir_for_tests(prev_dir);
    set_proxy_bridge_binary_for_tests(prev_bin);
}

#[test]
fn selects_latest_platform_release_asset_across_per_platform_tags() {
    let releases = serde_json::json!([
        {
            "tag_name": "v9.9.9_Macos_Beta",
            "draft": false,
            "prerelease": true,
            "assets": [
                {
                    "name": "ProxyBridge-v9.9.9-Universal-Installer.pkg",
                    "size": 123,
                    "browser_download_url": "https://example.invalid/beta.pkg"
                }
            ]
        },
        {
            "tag_name": "v4.4.0_Windows",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "ProxyBridge-Setup-4.4.0.exe",
                    "size": 822000,
                    "digest": "sha256:9215b580de4e98e8d28c88273137aa642cda05a23eab5ff9fa7c3cf500d24a5a",
                    "browser_download_url": "https://example.invalid/ProxyBridge-Setup-4.4.0.exe"
                }
            ]
        },
        {
            "tag_name": "v4.3.0_Macos",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "ProxyBridge-v4.3.0-Universal-Installer.pkg",
                    "size": 3001263,
                    "digest": "sha256:acc5c06c8a06ebe8d7ef99d3472bc0dbc2e15e7651c7a1191de81af668e457d2",
                    "browser_download_url": "https://example.invalid/ProxyBridge-v4.3.0-Universal-Installer.pkg"
                }
            ]
        },
        {
            "tag_name": "v4.2.0_Linux",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "ProxyBridge-Linux-arm64-v4.2.0_Linux.tar.gz",
                    "size": 968461,
                    "digest": "sha256:df40fb79790a54d32905ebaa27808134d038d9a5faffcd0d093226b5fec147e5",
                    "browser_download_url": "https://example.invalid/arm64.tar.gz"
                },
                {
                    "name": "ProxyBridge-Linux-x64-v4.2.0_Linux.tar.gz",
                    "size": 943060,
                    "digest": "sha256:9c626e48cbff17f4ba68fa98af4f340ddae48bd2541745d1c9c02acb915e191d",
                    "browser_download_url": "https://example.invalid/x64.tar.gz"
                }
            ]
        }
    ]);

    let mac = select_latest_platform_release_asset(&releases, "macos", "aarch64").unwrap();
    assert_eq!(mac.tag_name, "v4.3.0_Macos");
    assert_eq!(mac.asset_name, "ProxyBridge-v4.3.0-Universal-Installer.pkg");
    assert_eq!(
        mac.sha256_hex.as_deref(),
        Some("acc5c06c8a06ebe8d7ef99d3472bc0dbc2e15e7651c7a1191de81af668e457d2")
    );

    let win = select_latest_platform_release_asset(&releases, "windows", "x86_64").unwrap();
    assert_eq!(win.tag_name, "v4.4.0_Windows");
    assert_eq!(win.asset_name, "ProxyBridge-Setup-4.4.0.exe");

    let lin_arm = select_latest_platform_release_asset(&releases, "linux", "aarch64").unwrap();
    assert_eq!(lin_arm.asset_name, "ProxyBridge-Linux-arm64-v4.2.0_Linux.tar.gz");

    let lin_x64 = select_latest_platform_release_asset(&releases, "linux", "x86_64").unwrap();
    assert_eq!(lin_x64.asset_name, "ProxyBridge-Linux-x64-v4.2.0_Linux.tar.gz");
}

#[test]
fn builds_macos_cli_args_and_honest_effective_proxy_labels() {
    assert_eq!(
        build_macos_proxy_bridge_cli_args(Path::new("/usr/local/bin/proxybridge")),
        vec!["--profile", "-", "--verbose", "1"]
    );
    assert_eq!(
        build_macos_proxy_bridge_cli_args(Path::new(
            "/Applications/ProxyBridge.app/Contents/MacOS/ProxyBridge"
        )),
        vec!["--cli", "--profile", "-", "--verbose", "1"]
    );

    let not_installed = ProxyBridgeStatus::default();
    let msg_missing =
        format_effective_gemini_target_proxy("http://127.0.0.1:7890", &not_installed, true);
    assert!(msg_missing.contains("未装 ProxyBridge"));

    let ready = ProxyBridgeStatus {
        installed: true,
        ..Default::default()
    };
    let msg_ready = format_effective_gemini_target_proxy("http://127.0.0.1:7890", &ready, true);
    assert!(msg_ready.contains("ProxyBridge 就绪"));

    let running = ProxyBridgeStatus {
        installed: true,
        managed_running: true,
        active_proxy_display: Some("http://127.0.0.1:7890".to_string()),
        ..Default::default()
    };
    let msg_running = format_effective_gemini_target_proxy("http://127.0.0.1:7890", &running, true);
    assert!(msg_running.contains("ProxyBridge 免 TUN 接管中"));

    let awaiting = ProxyBridgeStatus {
        installed: true,
        managed_running: true,
        awaiting_approval: true,
        active_proxy_display: Some("http://127.0.0.1:7890".to_string()),
        ..Default::default()
    };
    let msg_wait = format_effective_gemini_target_proxy("http://127.0.0.1:7890", &awaiting, true);
    assert!(msg_wait.contains("等待系统设置授权"));

    assert_eq!(
        format_effective_gemini_target_proxy("direct", &not_installed, true),
        "直连 (direct)"
    );
}

#[tokio::test]
async fn downloads_verifies_sha256_reuses_cache_and_rejects_corrupted_payload() {
    let tmp = TempDir::new().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    std::fs::create_dir_all(&runtime_dir).unwrap();

    let payload = b"FAKE-NOTARIZED-PKG-CONTENT-FOR-TEST".to_vec();
    let digest = Sha256::digest(&payload);
    let mut good_sha = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut good_sha, "{b:02x}");
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let payload_for_srv = payload.clone();
    let good_sha_for_srv = good_sha.clone();
    let server = tokio::spawn(async move {
        for _ in 0..8 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut req_buf = [0u8; 2048];
            let n = sock.read(&mut req_buf).await.unwrap_or(0);
            let req_line = String::from_utf8_lossy(&req_buf[..n])
                .lines()
                .next()
                .unwrap_or("")
                .to_string();
            let path = req_line.split_whitespace().nth(1).unwrap_or("/");
            let (content_type, body): (&str, Vec<u8>) = if path == "/releases-good" {
                let json = serde_json::json!([{
                    "tag_name": "v4.3.0_Macos",
                    "draft": false,
                    "prerelease": false,
                    "assets": [{
                        "name": "ProxyBridge-v4.3.0-Universal-Installer.pkg",
                        "size": payload_for_srv.len(),
                        "digest": format!("sha256:{good_sha_for_srv}"),
                        "browser_download_url": format!("http://{addr}/pkg-file")
                    }]
                }]);
                ("application/json", serde_json::to_vec(&json).unwrap())
            } else if path == "/releases-bad" {
                let json = serde_json::json!([{
                    "tag_name": "v4.3.1_Macos",
                    "draft": false,
                    "prerelease": false,
                    "assets": [{
                        "name": "ProxyBridge-v4.3.1-Universal-Installer.pkg",
                        "size": payload_for_srv.len(),
                        "digest": format!("sha256:{}", "0".repeat(64)),
                        "browser_download_url": format!("http://{addr}/pkg-file")
                    }]
                }]);
                ("application/json", serde_json::to_vec(&json).unwrap())
            } else {
                ("application/octet-stream", payload_for_srv.clone())
            };
            let resp_head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = sock.write_all(resp_head.as_bytes()).await;
            let _ = sock.write_all(&body).await;
            let _ = sock.shutdown().await;
        }
    });

    let prev_dir = set_proxy_bridge_runtime_dir_for_tests(Some(runtime_dir.clone()));
    let prev_api =
        set_proxy_bridge_releases_api_url_for_tests(Some(format!("http://{addr}/releases-good")));

    // 1. 首次下载并校验 SHA-256 成功
    let first = download_and_verify_proxy_bridge_asset(Some("direct"), "macos", "aarch64")
        .await
        .expect("first download should succeed");
    assert!(first.sha256_verified);
    assert!(!first.reused_cache);
    assert_eq!(std::fs::read(&first.local_path).unwrap(), payload);

    // 2. 二次调用直接复用本地校验缓存
    let second = download_and_verify_proxy_bridge_asset(Some("direct"), "macos", "aarch64")
        .await
        .expect("cached download should reuse local file");
    assert!(second.sha256_verified);
    assert!(second.reused_cache);
    assert_eq!(second.local_path, first.local_path);

    // 3. 篡改 SHA-256 摘要必须拒绝写入
    set_proxy_bridge_releases_api_url_for_tests(Some(format!("http://{addr}/releases-bad")));
    let bad = download_and_verify_proxy_bridge_asset(Some("direct"), "macos", "aarch64").await;
    assert!(bad.is_err());
    assert!(bad.unwrap_err().to_string().contains("SHA-256 校验失败"));
    assert!(
        !runtime_dir
            .join("downloads/ProxyBridge-v4.3.1-Universal-Installer.pkg")
            .exists()
    );

    set_proxy_bridge_releases_api_url_for_tests(prev_api);
    set_proxy_bridge_runtime_dir_for_tests(prev_dir);
    server.abort();
}

#[cfg(unix)]
#[test]
fn clears_awaiting_approval_once_proxy_bridge_logs_redirecting_traffic() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = TempDir::new().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    std::fs::create_dir_all(&runtime_dir).unwrap();

    let stub_bin = tmp.path().join("fake-proxybridge-approval.sh");
    let script = r#"#!/bin/sh
trap 'exit 0' TERM INT
cat > /dev/null
echo "ProxyBridge CLI 4.3.0"
echo "Extension: waiting for your approval. Open System Settings > Privacy & Security and click Allow"
sleep 1
echo "Extension: active"
echo "Redirecting traffic. Press Ctrl+C to stop."
while true; do
  sleep 1
done
"#;
    std::fs::write(&stub_bin, script).unwrap();
    std::fs::set_permissions(&stub_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let prev_bin = set_proxy_bridge_binary_for_tests(Some(stub_bin));
    let prev_dir = set_proxy_bridge_runtime_dir_for_tests(Some(runtime_dir));
    let prev_gui = set_proxy_bridge_gui_running_for_tests(Some(false));

    let started = ensure_proxy_bridge_for_gemini(
        "auto",
        Some("http://127.0.0.1:7890"),
        Some("/Applications/Gemini.app"),
        true,
        false,
    )
    .expect("approval start should succeed");
    assert!(matches!(
        started,
        ProxyBridgeStartOutcome::AwaitingSystemApproval { .. }
    ));
    assert!(inspect_proxy_bridge_status().awaiting_approval);

    // 模拟用户在系统设置点击允许后日志打印 Redirecting traffic：状态应自动清除 awaiting_approval 并转为就绪
    std::thread::sleep(std::time::Duration::from_millis(1400));
    let after = inspect_proxy_bridge_status();
    assert!(after.managed_running);
    assert!(
        !after.awaiting_approval,
        "awaiting_approval must clear once Redirecting traffic is logged"
    );

    let reused = ensure_proxy_bridge_for_gemini(
        "auto",
        Some("http://127.0.0.1:7890"),
        Some("/Applications/Gemini.app"),
        true,
        false,
    )
    .expect("reuse after approval should return Running");
    assert!(matches!(
        reused,
        ProxyBridgeStartOutcome::Running {
            reused_existing: true,
            ..
        }
    ));

    let _ = stop_managed_proxy_bridge();
    set_proxy_bridge_gui_running_for_tests(prev_gui);
    set_proxy_bridge_runtime_dir_for_tests(prev_dir);
    set_proxy_bridge_binary_for_tests(prev_bin);
}

#[test]
fn discovers_bundled_proxy_bridge_for_windows_and_linux_and_skips_macos() {
    let tmp = TempDir::new().unwrap();
    let plugin_dir = tmp.path().join("installed/gemini");
    let bundled_dir = plugin_dir.join(BUNDLED_PROXY_BRIDGE_REL_DIR);
    let fake_exe = plugin_dir.join("bin/swivox-plugin-gemini");
    std::fs::create_dir_all(&bundled_dir).unwrap();
    std::fs::create_dir_all(fake_exe.parent().unwrap()).unwrap();
    std::fs::write(&fake_exe, b"bin").unwrap();

    // 既支持由 plugin_dir 解析，也支持从 <plugin_dir>/bin/<exe> 反推
    assert_eq!(
        resolve_bundled_proxy_bridge_dir_from(Some(&plugin_dir), None),
        Some(bundled_dir.clone())
    );
    assert_eq!(
        resolve_bundled_proxy_bridge_dir_from(None, Some(&fake_exe)),
        Some(bundled_dir.clone())
    );

    // 写入元数据与不完整的 Windows 文件集合（缺少 WinDivert64.sys）-> 必须拒绝
    std::fs::write(
        bundled_dir.join(BUNDLED_PROXY_BRIDGE_META_FILE),
        r#"{"schemaVersion":1,"version":"4.4.0","tagName":"v4.4.0_Windows","license":"MIT"}"#,
    )
    .unwrap();
    std::fs::write(bundled_dir.join("ProxyBridge_CLI.exe"), b"MZ-cli").unwrap();
    std::fs::write(bundled_dir.join("ProxyBridgeCore.dll"), b"MZ-core").unwrap();
    std::fs::write(bundled_dir.join("WinDivert.dll"), b"MZ-wd").unwrap();
    assert!(
        discover_bundled_proxy_bridge_for_os(&bundled_dir, "windows").is_none(),
        "incomplete Windows runtime missing WinDivert64.sys must not be accepted"
    );

    // 补齐 WinDivert64.sys -> Windows 探测通过并返回版本号
    for name in BUNDLED_WINDOWS_REQUIRED_FILES {
        if !bundled_dir.join(name).is_file() {
            std::fs::write(bundled_dir.join(name), b"MZ-sys").unwrap();
        }
    }
    let win_found =
        discover_bundled_proxy_bridge_for_os(&bundled_dir, "windows").expect("windows bundled");
    assert_eq!(win_found.binary_path, bundled_dir.join("ProxyBridge_CLI.exe"));
    assert_eq!(win_found.runtime_dir, bundled_dir);
    assert_eq!(win_found.version.as_deref(), Some("4.4.0"));

    // Linux 写入 ProxyBridge 二进制 -> 探测通过
    std::fs::write(bundled_dir.join("ProxyBridge"), b"\x7fELF-linux").unwrap();
    let lin_found =
        discover_bundled_proxy_bridge_for_os(&bundled_dir, "linux").expect("linux bundled");
    assert_eq!(lin_found.binary_path, bundled_dir.join("ProxyBridge"));
    assert_eq!(lin_found.version.as_deref(), Some("4.4.0"));

    // 方案 B 硬约束：macOS 绝不使用内置二进制，始终返回 None（借用上游已公证 ProxyBridge.app）
    assert!(discover_bundled_proxy_bridge_for_os(&bundled_dir, "macos").is_none());
    assert!(discover_bundled_proxy_bridge_for_os(&bundled_dir, "darwin").is_none());

    // 启动工作目录：Win/Linux 绑定二进制所在父目录加载同目录 DLL/驱动；macOS 不切换
    assert_eq!(
        proxy_bridge_spawn_working_dir(&win_found.binary_path, false),
        Some(bundled_dir.clone())
    );
    assert_eq!(
        proxy_bridge_spawn_working_dir(&win_found.binary_path, true),
        None
    );
}

#[test]
fn formats_bundled_proxy_bridge_effective_proxy_labels() {
    let bundled_ready = ProxyBridgeStatus {
        installed: true,
        bundled: true,
        version: Some("4.4.0".to_string()),
        ..Default::default()
    };
    let ready_auto =
        format_effective_gemini_target_proxy("http://127.0.0.1:7890", &bundled_ready, true);
    assert!(ready_auto.contains("内置 ProxyBridge 就绪"));
    let ready_off =
        format_effective_gemini_target_proxy("http://127.0.0.1:7890", &bundled_ready, false);
    assert!(ready_off.contains("内置 ProxyBridge 自动联动已关"));

    let bundled_running = ProxyBridgeStatus {
        installed: true,
        bundled: true,
        managed_running: true,
        active_proxy_display: Some("socks5://127.0.0.1:7891".to_string()),
        ..Default::default()
    };
    let running_label =
        format_effective_gemini_target_proxy("socks5://127.0.0.1:7891", &bundled_running, true);
    assert!(running_label.contains("内置 ProxyBridge 免 TUN 接管中"));
}

#[test]
fn validates_windows_tasklist_image_name_and_redacts_proxy_credentials_in_ui_labels() {
    let pb_csv = "\"ProxyBridge_CLI.exe\",\"4242\",\"Console\",\"1\",\"8,432 K\"\r\n";
    assert!(windows_tasklist_matches_proxy_bridge(pb_csv, 4242));
    assert!(!windows_tasklist_matches_proxy_bridge(pb_csv, 9999));

    // Reused PID belonging to an unrelated process MUST NOT match
    let reused_csv = "\"chrome.exe\",\"4242\",\"Console\",\"1\",\"124,000 K\"\r\n";
    assert!(!windows_tasklist_matches_proxy_bridge(reused_csv, 4242));
    assert!(!windows_tasklist_matches_proxy_bridge(
        "INFO: No tasks are running which match the specified criteria.\r\n",
        4242
    ));

    // Proxy credentials must never leak into UI/toast labels
    let raw_auth_proxy = "socks5://alice:top_s3cr3t_pw@127.0.0.1:7891";
    assert_eq!(
        redact_proxy_url_for_display(raw_auth_proxy),
        "socks5://127.0.0.1:7891"
    );
    let st = ProxyBridgeStatus {
        installed: true,
        bundled: true,
        ..Default::default()
    };
    let formatted = format_effective_gemini_target_proxy(raw_auth_proxy, &st, true);
    assert!(formatted.contains("socks5://127.0.0.1:7891"));
    assert!(
        !formatted.contains("top_s3cr3t_pw") && !formatted.contains("alice"),
        "formatted UI label leaked proxy credentials: {formatted}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn rpc_shutdown_and_eof_automatically_stop_managed_proxy_bridge() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::Arc;
    use swivox_plugin_api::{PluginRuntimeContext, run_stdio_rpc_with_io};
    use swivox_plugin_gemini::GeminiStdioRpcHandler;

    let tmp = TempDir::new().unwrap();
    let runtime_dir = tmp.path().join("data");
    std::fs::create_dir_all(&runtime_dir).unwrap();

    let stub_bin = tmp.path().join("fake-proxybridge-shutdown.sh");
    let script = r#"#!/bin/sh
trap 'exit 0' TERM INT
cat > /dev/null
echo "Redirecting traffic. Press Ctrl+C to stop."
while true; do
  sleep 1
done
"#;
    std::fs::write(&stub_bin, script).unwrap();
    std::fs::set_permissions(&stub_bin, std::fs::Permissions::from_mode(0o755)).unwrap();

    let prev_bin = set_proxy_bridge_binary_for_tests(Some(stub_bin));
    let prev_dir = set_proxy_bridge_runtime_dir_for_tests(Some(runtime_dir.clone()));
    let prev_gui = set_proxy_bridge_gui_running_for_tests(Some(false));

    // Case 1: stdin EOF (host crash) stops managed ProxyBridge via fallback on_shutdown
    ensure_proxy_bridge_for_gemini(
        "auto",
        Some("http://127.0.0.1:7890"),
        Some("/Applications/Gemini.app"),
        true,
        false,
    )
    .expect("start stub before EOF test");
    assert!(inspect_proxy_bridge_status().managed_running);

    let (cli_io, srv_io) = tokio::io::duplex(4096);
    let (srv_r, srv_w) = tokio::io::split(srv_io);
    drop(cli_io); // Immediate EOF without lifecycle.shutdown
    let ctx = PluginRuntimeContext {
        plugin_dir: tmp.path().join("plugin"),
        data_dir: runtime_dir,
        swivox_dir: tmp.path().to_path_buf(),
    };
    run_stdio_rpc_with_io(Arc::new(GeminiStdioRpcHandler), ctx, srv_r, srv_w)
        .await
        .expect("rpc server exits cleanly on EOF");
    assert!(
        !inspect_proxy_bridge_status().managed_running,
        "managed ProxyBridge must be stopped when plugin worker receives stdin EOF"
    );

    set_proxy_bridge_gui_running_for_tests(prev_gui);
    set_proxy_bridge_runtime_dir_for_tests(prev_dir);
    set_proxy_bridge_binary_for_tests(prev_bin);
}
