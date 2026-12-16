use swivox_core::install::companion_binary_path_from_exe_with_env;
use swivox_core::watcher::{
    LINUX_AUTOSTART_FILE_NAME, MACOS_WATCHER_LABEL, build_spawn_launcher_command,
    build_watcher_install_plan, cdp_listening, codex_process_ids, disable_watcher_at,
    enable_watcher_at, filter_killable_launcher_processes, is_stable_autostart_executable,
    linux_autostart_desktop_entry, linux_autostart_desktop_path_at, linux_autostart_installed_at,
    macos_launch_agent_installed_at, macos_launch_agent_path_at, macos_launch_agent_plist,
    macos_launcher_process_names, process_id_is_running, process_ids_still_running,
    remove_linux_autostart_at, remove_macos_launch_agent_at, should_recover_stale_launcher,
    watcher_disabled_flag, windows_startup_approved_is_disabled, write_linux_autostart_at,
    write_macos_launch_agent_at,
};

#[cfg(windows)]
use swivox_core::watcher::{
    WindowsProcessInfo, find_codex_processes_from_snapshot,
    find_session_index_cleanup_blocking_processes_from_snapshot,
};

#[test]
fn cdp_listening_returns_true_for_bound_loopback_port() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();

    assert!(cdp_listening(port));
}

#[test]
fn cdp_listening_returns_true_for_bound_ipv6_loopback_port() {
    let listener = std::net::TcpListener::bind("[::1]:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    assert!(cdp_listening(port));
}

#[test]
fn cdp_listening_returns_false_for_closed_port() {
    let port = {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.local_addr().unwrap().port()
    };

    assert!(!cdp_listening(port));
}

#[test]
fn watcher_enable_and_disable_toggle_flag() {
    let dir = tempfile::tempdir().unwrap();
    let flag = watcher_disabled_flag(dir.path());

    disable_watcher_at(dir.path()).unwrap();
    assert!(flag.exists());

    enable_watcher_at(dir.path()).unwrap();
    assert!(!flag.exists());
}

#[test]
fn macos_launch_agent_registers_the_gui_at_login() {
    let home = tempfile::tempdir().unwrap();
    let launcher = home
        .path()
        .join("Swivox.app/Contents/MacOS/Swivox");
    assert!(!macos_launch_agent_installed_at(home.path()));

    let path = write_macos_launch_agent_at(home.path(), &launcher).unwrap();

    assert_eq!(path, macos_launch_agent_path_at(home.path()));
    assert_eq!(
        path.file_name().unwrap().to_string_lossy(),
        format!("{MACOS_WATCHER_LABEL}.plist")
    );
    assert!(
        path.parent()
            .unwrap()
            .ends_with(std::path::Path::new("Library").join("LaunchAgents"))
    );
    assert!(macos_launch_agent_installed_at(home.path()));

    let plist = std::fs::read_to_string(&path).unwrap();
    assert!(plist.contains(&format!("<string>{MACOS_WATCHER_LABEL}</string>")));
    assert!(plist.contains(&launcher.to_string_lossy().to_string()));
    assert!(plist.contains("<string>--autostart</string>"));
    assert!(plist.contains("<key>RunAtLoad</key>\n  <true/>"));
    assert!(plist.contains("<key>LimitLoadToSessionType</key>\n  <string>Aqua</string>"));

    remove_macos_launch_agent_at(home.path()).unwrap();
    assert!(!macos_launch_agent_installed_at(home.path()));
    // 重复移除是幂等的：界面关掉开关时不会因为文件已不存在而报错。
    remove_macos_launch_agent_at(home.path()).unwrap();
}

#[test]
fn macos_launch_agent_plist_escapes_the_executable_path() {
    let plist = macos_launch_agent_plist(std::path::Path::new(
        "/Applications/A&B <x>.app/Contents/MacOS/Swivox",
    ));

    assert!(plist.contains("/Applications/A&amp;B &lt;x&gt;.app/Contents/MacOS/Swivox"));
    assert!(!plist.contains("A&B <x>"));
}

#[test]
fn watcher_install_plan_opens_the_gui_at_logon() {
    let plan = build_watcher_install_plan("C:/Tools/swivox.exe".into(), 9333);

    assert_eq!(plan.run_value_name, "SwivoxWatcher");
    assert_eq!(
        plan.run_value,
        "\"C:/Tools/swivox.exe\" --autostart"
    );
    assert_eq!(plan.shortcut_name, "SwivoxWatcher.lnk");
    assert_eq!(plan.shortcut_target, "C:/Tools/swivox.exe");
    assert_eq!(plan.shortcut_arguments, "--autostart");
}

#[test]
fn startup_command_opens_only_the_unified_gui() {
    let command = build_spawn_launcher_command("C:/Tools/swivox.exe", 9444);

    assert_eq!(command[0], "C:/Tools/swivox.exe");
    assert_eq!(command, ["C:/Tools/swivox.exe", "--autostart"]);
    assert!(!command.iter().any(|part| part.contains("manager")));
}

#[test]
fn codex_process_filter_keeps_only_windowsapps_codex_processes() {
    let processes = [
        (
            11,
            r"C:\Program Files\WindowsApps\OpenAI.Codex_1.0.0.0_x64__abc\app\Codex.exe",
        ),
        (12, r"C:\Tools\Codex.exe"),
        (
            13,
            r"C:\Program Files\WindowsApps\Other.App_1.0.0.0_x64__abc\app\Codex.exe",
        ),
    ];

    assert_eq!(codex_process_ids(processes), vec![11]);
}

#[test]
fn codex_process_filter_keeps_chatgpt_desktop_package_processes() {
    let processes = [
        (
            21,
            r"C:\Program Files\WindowsApps\OpenAI.ChatGPT-Desktop_1.2026.133.0_x64__abc\app\ChatGPT.exe",
        ),
        (
            22,
            r"C:\Program Files\WindowsApps\OpenAI.Codex_26.707.3748.0_x64__abc\app\ChatGPT.exe",
        ),
        (
            23,
            r"C:\Program Files\WindowsApps\OpenAI.ChatGPT-Desktop_1.2026.133.0_x64__abc\app\resources\ChatGPT.exe",
        ),
        (
            24,
            r"C:\Program Files\WindowsApps\Other.ChatGPT_1.0.0.0_x64__abc\app\ChatGPT.exe",
        ),
    ];

    assert_eq!(codex_process_ids(processes), vec![21, 22]);
}

#[test]
fn launcher_process_filter_protects_current_process_ancestry() {
    let processes = [
        (10, 0, "swivox.exe"),
        (20, 10, "swivox.exe"),
        (30, 20, "swivox.exe"),
        (40, 10, "swivox.exe"),
        (50, 10, "swivox-manager.exe"),
    ];

    assert_eq!(filter_killable_launcher_processes(processes, 30), vec![40]);
}

#[test]
fn macos_launcher_process_names_cover_development_and_packaged_binaries() {
    assert_eq!(
        macos_launcher_process_names(),
        ["swivox", "Swivox"]
    );
}

#[test]
fn stale_launcher_recovery_only_runs_when_codex_and_cdp_are_absent() {
    assert!(should_recover_stale_launcher(false, false));
    assert!(!should_recover_stale_launcher(true, false));
    assert!(!should_recover_stale_launcher(false, true));
    assert!(!should_recover_stale_launcher(true, true));
}

#[test]
fn stop_wait_tracks_only_expected_process_ids() {
    assert_eq!(
        process_ids_still_running(&[10, 20, 30], [5, 20, 40, 30]),
        vec![20, 30]
    );
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[test]
fn process_liveness_distinguishes_current_and_missing_processes() {
    assert_eq!(process_id_is_running(std::process::id()), Some(true));
    assert_eq!(process_id_is_running(u32::MAX), Some(false));
}

#[cfg(windows)]
#[test]
fn find_codex_processes_finds_local_install_with_capitial_c() {
    let processes = [WindowsProcessInfo {
        process_id: 42,
        parent_process_id: 0,
        exe_file: "Codex.exe".to_string(),
        executable_path: Some(std::path::PathBuf::from(
            r"D:\360Downloads\codexapp\app\Codex.exe",
        )),
    }];

    assert_eq!(find_codex_processes_from_snapshot(&processes), vec![42]);
}

#[cfg(windows)]
#[test]
fn find_codex_processes_ignores_lowercase_local_cli_binary() {
    let processes = [WindowsProcessInfo {
        process_id: 43,
        parent_process_id: 0,
        exe_file: "codex.exe".to_string(),
        executable_path: Some(std::path::PathBuf::from(
            r"D:\360Downloads\codexapp\app\codex.exe",
        )),
    }];

    assert!(find_codex_processes_from_snapshot(&processes).is_empty());
}

#[cfg(windows)]
#[test]
fn find_codex_processes_ignores_npm_cli_binary() {
    let processes = [WindowsProcessInfo {
        process_id: 44,
        parent_process_id: 0,
        exe_file: "codex.exe".to_string(),
        executable_path: Some(std::path::PathBuf::from(
            r"C:\Users\me\AppData\Roaming\npm\node_modules\@openai\codex\node_modules\@openai\codex-win32-x64\vendor\x86_64-pc-windows-msvc\bin\codex.exe",
        )),
    }];

    assert!(find_codex_processes_from_snapshot(&processes).is_empty());
}

#[cfg(windows)]
#[test]
fn find_codex_processes_ignores_packaged_resource_cli_binary() {
    let processes = [WindowsProcessInfo {
        process_id: 45,
        parent_process_id: 0,
        exe_file: "codex.exe".to_string(),
        executable_path: Some(std::path::PathBuf::from(
            r"C:\Program Files\WindowsApps\OpenAI.Codex_1.0.0.0_x64__abc\app\resources\codex.exe",
        )),
    }];

    assert!(find_codex_processes_from_snapshot(&processes).is_empty());
}

#[cfg(windows)]
#[test]
fn find_codex_processes_combines_store_and_local_installs() {
    let processes = [
        WindowsProcessInfo {
            process_id: 11,
            parent_process_id: 0,
            exe_file: "ChatGPT.exe".to_string(),
            executable_path: Some(std::path::PathBuf::from(
                r"C:\Program Files\WindowsApps\OpenAI.ChatGPT-Desktop_1.2026.133.0_x64__abc\app\ChatGPT.exe",
            )),
        },
        WindowsProcessInfo {
            process_id: 42,
            parent_process_id: 0,
            exe_file: "Codex.exe".to_string(),
            executable_path: Some(std::path::PathBuf::from(
                r"D:\360Downloads\codexapp\app\Codex.exe",
            )),
        },
    ];

    assert_eq!(find_codex_processes_from_snapshot(&processes), vec![11, 42]);
}

#[cfg(windows)]
#[test]
fn session_index_cleanup_process_guard_blocks_desktop_apps_but_not_cli() {
    let processes = [
        WindowsProcessInfo {
            process_id: 11,
            parent_process_id: 0,
            exe_file: "ChatGPT.exe".to_string(),
            executable_path: Some(std::path::PathBuf::from(
                r"C:\Program Files\WindowsApps\OpenAI.ChatGPT-Desktop_1.2026.133.0_x64__abc\app\ChatGPT.exe",
            )),
        },
        WindowsProcessInfo {
            process_id: 12,
            parent_process_id: 0,
            exe_file: "ChatGPT.exe".to_string(),
            executable_path: Some(std::path::PathBuf::from(r"D:\Portable\ChatGPT\ChatGPT.exe")),
        },
        WindowsProcessInfo {
            process_id: 13,
            parent_process_id: 0,
            exe_file: "Codex.exe".to_string(),
            executable_path: Some(std::path::PathBuf::from(r"D:\Portable\Codex\Codex.exe")),
        },
        WindowsProcessInfo {
            process_id: 14,
            parent_process_id: 0,
            exe_file: "codex.exe".to_string(),
            executable_path: Some(std::path::PathBuf::from(
                r"C:\Users\me\AppData\Roaming\npm\node_modules\@openai\codex\bin\codex.exe",
            )),
        },
    ];

    assert_eq!(
        find_session_index_cleanup_blocking_processes_from_snapshot(&processes),
        vec![11, 12, 13]
    );
    assert_eq!(find_codex_processes_from_snapshot(&processes), vec![11, 13]);
}

#[cfg(windows)]
#[test]
fn find_codex_processes_ignores_unrelated_processes() {
    let processes = [
        WindowsProcessInfo {
            process_id: 10,
            parent_process_id: 0,
            exe_file: "notepad.exe".to_string(),
            executable_path: Some(std::path::PathBuf::from(r"C:\Windows\notepad.exe")),
        },
        WindowsProcessInfo {
            process_id: 20,
            parent_process_id: 0,
            exe_file: "swivox.exe".to_string(),
            executable_path: Some(std::path::PathBuf::from(
                r"D:\Programs\Swivox\swivox.exe",
            )),
        },
    ];

    assert!(find_codex_processes_from_snapshot(&processes).is_empty());
}

#[test]
fn linux_xdg_autostart_writes_checks_and_removes_desktop_entry() {
    let config_home = tempfile::tempdir().unwrap();
    let exe = config_home.path().join("bin/Swivox App$1%.AppImage");

    assert!(!linux_autostart_installed_at(config_home.path()));

    let path = write_linux_autostart_at(config_home.path(), &exe).unwrap();
    assert_eq!(path, linux_autostart_desktop_path_at(config_home.path()));
    assert_eq!(
        path.file_name().unwrap().to_string_lossy(),
        LINUX_AUTOSTART_FILE_NAME
    );
    assert!(linux_autostart_installed_at(config_home.path()));

    let entry = std::fs::read_to_string(&path).unwrap();
    assert!(entry.contains("Type=Application"));
    assert!(entry.contains("X-GNOME-Autostart-enabled=true"));
    assert!(entry.contains("Hidden=false"));
    assert!(entry.contains("Swivox App\\$1%%.AppImage\" --autostart"));
    assert_eq!(entry, linux_autostart_desktop_entry(&exe));

    // 用户或桌面环境写入 Hidden=true 时，应判定为未开启自启。
    std::fs::write(&path, entry.replace("Hidden=false", "Hidden=true")).unwrap();
    assert!(!linux_autostart_installed_at(config_home.path()));

    // 重新写入后立即恢复。
    write_linux_autostart_at(config_home.path(), &exe).unwrap();
    assert!(linux_autostart_installed_at(config_home.path()));

    remove_linux_autostart_at(config_home.path()).unwrap();
    assert!(!linux_autostart_installed_at(config_home.path()));
    remove_linux_autostart_at(config_home.path()).unwrap();
}

#[test]
fn windows_startup_approved_disabled_bit_is_parsed_accurately() {
    // 0x02 / 0x06 为任务管理器启用状态
    assert!(!windows_startup_approved_is_disabled(&[0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    assert!(!windows_startup_approved_is_disabled(&[0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
    assert!(!windows_startup_approved_is_disabled(&[]));
    // 0x03 / 0x07 为任务管理器禁用状态
    assert!(windows_startup_approved_is_disabled(&[0x03, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]));
    assert!(windows_startup_approved_is_disabled(&[0x07, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
}

#[test]
fn stable_autostart_executable_filters_dev_build_and_temp_mounts() {
    let dir = tempfile::tempdir().unwrap();
    let dev_bin = dir.path().join("target/debug/swivox");
    std::fs::create_dir_all(dev_bin.parent().unwrap()).unwrap();
    std::fs::write(&dev_bin, b"bin").unwrap();
    assert!(!is_stable_autostart_executable(&dev_bin));

    let rel_bin = dir.path().join("target/release/swivox");
    std::fs::create_dir_all(rel_bin.parent().unwrap()).unwrap();
    std::fs::write(&rel_bin, b"bin").unwrap();
    assert!(!is_stable_autostart_executable(&rel_bin));
}

#[test]
fn companion_binary_prefers_linux_appimage_and_preserves_case_variants() {
    let mounted = std::path::Path::new("/tmp/.mount_Swivox1234/usr/bin/swivox");
    assert_eq!(
        companion_binary_path_from_exe_with_env(
            mounted,
            "swivox",
            Some("/home/user/Applications/Swivox.AppImage"),
        ),
        std::path::PathBuf::from("/home/user/Applications/Swivox.AppImage")
    );

    let cap_win = std::path::Path::new("/opt/Swivox/Swivox");
    assert_eq!(
        companion_binary_path_from_exe_with_env(cap_win, "swivox", None),
        std::path::PathBuf::from("/opt/Swivox/Swivox")
    );
}
