use swivox_plugin_gemini::proxy_bridge::{
    ProxyBridgeStartOutcome, build_macos_gemini_process_pattern, build_macos_pbprofile_json,
    build_win_linux_pbprofile_json, ensure_proxy_bridge_for_gemini, inspect_proxy_bridge_status,
    parse_proxy_endpoint, proxy_bridge_profile_path, set_proxy_bridge_binary_for_tests,
    set_proxy_bridge_gui_running_for_tests, set_proxy_bridge_runtime_dir_for_tests,
    stop_managed_proxy_bridge,
};
use tempfile::TempDir;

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
