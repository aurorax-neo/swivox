//! `Gemini.app` 原生加密会话保险库（`app-sessions/<account_id>/`）自动捕获、首次登录清理隔离与多账号免登录热切测试。

use chrono::Utc;
use swivox_core::antigravity::AntigravityTokenData;
use swivox_plugin_gemini::accounts::{
    GeminiAccount, GeminiPluginState, capture_live_gemini_app_session_now, delete_gemini_account,
    load_gemini_state, reset_active_account_session_vault, save_gemini_state,
    set_dot_gemini_dir_for_tests, set_gemini_accounts_path_for_tests,
    should_restart_running_app_on_launch, switch_gemini_account, sync_or_capture_live_gemini_session,
};
use swivox_plugin_gemini::build_standard_gemini_accounts_snapshot;
use swivox_plugin_gemini::oauth::GEMINI_MACOS_CLIENT_KEY;
use swivox_plugin_gemini::process::set_force_gemini_stopped_for_tests;
use swivox_plugin_gemini::session_vault::{
    SessionPrepareOutcome, account_has_bound_app_session, account_vault_dir,
    has_authenticated_argo_config, prepare_live_session_for_stopped_app,
    set_gemini_app_support_dir_for_tests, set_gemini_http_storages_dir_for_tests,
};

fn make_native_account(id: &str, email: &str) -> GeminiAccount {
    let now = Utc::now().timestamp();
    GeminiAccount {
        id: id.to_string(),
        email: email.to_string(),
        name: Some(email.to_string()),
        label: None,
        token: AntigravityTokenData {
            access_token: format!("ya29.fresh_{id}"),
            refresh_token: format!("1//0g_rt_{id}"),
            expiry_timestamp: now + 3600,
            id_token: None,
            project_id: None,
            oauth_client_key: GEMINI_MACOS_CLIENT_KEY.to_string(),
            is_gcp_tos: false,
        },
        quota: None,
        proxy_mode: "inherit".to_string(),
        egress_proxy_url: None,
        disabled: false,
        disabled_reason: None,
        created_at: now,
        last_used: now,
    }
}

#[tokio::test]
async fn session_vault_captures_first_signin_and_hot_swaps_multi_account_encrypted_sessions() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let accounts_path = tmp.path().join("plugin-data/accounts.json");
    let dot_gemini_dir = tmp.path().join("dot-gemini");
    let app_support_dir = tmp.path().join("Library/Application Support/com.google.GeminiMacOS");
    let http_storages_dir = tmp.path().join("Library/HTTPStorages/com.google.GeminiMacOS");
    // 指向不存在的自定义 .app 路径，使 switch_gemini_account 在测试中视同客户端已停止，不触碰宿主机进程
    let fake_custom_app = tmp.path().join("NonExistentGemini.app");

    let prev_acc = set_gemini_accounts_path_for_tests(Some(accounts_path));
    let prev_dot = set_dot_gemini_dir_for_tests(Some(dot_gemini_dir));
    let prev_sup = set_gemini_app_support_dir_for_tests(Some(app_support_dir.clone()));
    let prev_http = set_gemini_http_storages_dir_for_tests(Some(http_storages_dir.clone()));
    let prev_stopped = set_force_gemini_stopped_for_tests(Some(true));

    let acc_a = make_native_account("acc-alpha", "alpha@example.com");
    let acc_b = make_native_account("acc-beta", "beta@example.com");
    save_gemini_state(&GeminiPluginState {
        active_account_id: Some(acc_a.id.clone()),
        mounted_app_account_id: None,
        accounts: vec![acc_a.clone(), acc_b.clone()],
        custom_app_path: fake_custom_app.display().to_string(),
        launch_proxy_mode: "direct".to_string(),
        launch_proxy_url: String::new(),
        ..Default::default()
    })
    .expect("save initial state");

    // 1. 首次启动前：alpha 尚未在 Gemini.app 中完成首次加密会话登录
    let snap_initial = build_standard_gemini_accounts_snapshot();
    assert!(
        snap_initial.accounts[0]
            .extra_meta
            .iter()
            .any(|m| m.contains("待首次客户端内登录绑定")),
        "expected unbound hint before first app sign-in: {:?}",
        snap_initial.accounts[0].extra_meta
    );

    {
        let mut st = load_gemini_state();
        let prep = prepare_live_session_for_stopped_app(&mut st, &acc_a.id).unwrap();
        assert_eq!(prep, SessionPrepareOutcome::NeedsInitialAppSignIn);
        assert_eq!(st.mounted_app_account_id.as_deref(), Some("acc-alpha"));
        save_gemini_state(&st).unwrap();
    }

    // 2. 模拟用户在弹出的 Gemini.app 窗口点击一次「登录」后，Argo 写出加密的 account_config + auth_alias_alpha 与 Cookie
    let live_cfg = app_support_dir.join("config");
    std::fs::create_dir_all(&live_cfg).unwrap();
    std::fs::create_dir_all(&http_storages_dir).unwrap();
    std::fs::write(live_cfg.join("account_config"), b"ARGO_ENC_CFG_ALPHA_V1").unwrap();
    std::fs::write(live_cfg.join("auth_alias_alpha"), b"ARGO_ENC_CRED_ALPHA_V1").unwrap();
    std::fs::write(
        http_storages_dir.join("httpstorages.sqlite"),
        b"SQLITE_COOKIES_ALPHA_V1",
    )
    .unwrap();

    assert!(has_authenticated_argo_config(&live_cfg));
    capture_live_gemini_app_session_now(true);

    let snap_after_a = build_standard_gemini_accounts_snapshot();
    assert!(account_has_bound_app_session(&acc_a.id, None));
    assert!(
        snap_after_a.accounts[0]
            .extra_meta
            .iter()
            .any(|m| m.contains("已绑定")),
        "expected bound badge after app sign-in: {:?}",
        snap_after_a.accounts[0].extra_meta
    );

    // 模拟运行期间 Argo 自动续期更新了 alpha 的磁盘密文
    std::fs::write(live_cfg.join("auth_alias_alpha"), b"ARGO_ENC_CRED_ALPHA_V2").unwrap();

    // 3. 切换到尚未绑定客户端会话的 beta：必须先无损备份 alpha 的 V2 密文，再清空 live 目录避免残留 alpha 登录态
    let sw_to_b = switch_gemini_account(&acc_b.id, false).await.unwrap();
    assert!(!sw_to_b.app_session_restored);
    assert!(!has_authenticated_argo_config(&live_cfg));
    assert!(!live_cfg.join("auth_alias_alpha").exists());
    assert_eq!(
        std::fs::read(account_vault_dir(&acc_a.id).join("config/auth_alias_alpha")).unwrap(),
        b"ARGO_ENC_CRED_ALPHA_V2"
    );

    // 4. 模拟 beta 在 Gemini.app 完成首次客户端登录
    std::fs::write(live_cfg.join("account_config"), b"ARGO_ENC_CFG_BETA_V1").unwrap();
    std::fs::write(live_cfg.join("auth_alias_beta"), b"ARGO_ENC_CRED_BETA_V1").unwrap();
    std::fs::write(
        http_storages_dir.join("httpstorages.sqlite"),
        b"SQLITE_COOKIES_BETA_V1",
    )
    .unwrap();

    // 5. 切回 alpha：必须自动归档 beta 会话，并原子恢复 alpha 的 V2 密文与 Cookie，实现免登录直达！
    let sw_back_to_a = switch_gemini_account(&acc_a.id, false).await.unwrap();
    assert!(sw_back_to_a.app_session_restored);
    assert!(account_has_bound_app_session(&acc_b.id, None));
    assert!(!live_cfg.join("auth_alias_beta").exists());
    assert_eq!(
        std::fs::read(live_cfg.join("account_config")).unwrap(),
        b"ARGO_ENC_CFG_ALPHA_V1"
    );
    assert_eq!(
        std::fs::read(live_cfg.join("auth_alias_alpha")).unwrap(),
        b"ARGO_ENC_CRED_ALPHA_V2"
    );
    assert_eq!(
        std::fs::read(http_storages_dir.join("httpstorages.sqlite")).unwrap(),
        b"SQLITE_COOKIES_ALPHA_V1"
    );

    // 6. 删除 beta 账号时清理 beta 的保险库快照，不影响当前生效的 alpha 会话
    delete_gemini_account(&acc_b.id).unwrap();
    assert!(!account_vault_dir(&acc_b.id).exists());
    assert!(has_authenticated_argo_config(&live_cfg));

    set_gemini_accounts_path_for_tests(prev_acc);
    set_dot_gemini_dir_for_tests(prev_dot);
    set_gemini_app_support_dir_for_tests(prev_sup);
    set_gemini_http_storages_dir_for_tests(prev_http);
    set_force_gemini_stopped_for_tests(prev_stopped);
}

#[tokio::test]
async fn launch_restart_policy_and_session_reset_work_end_to_end() {
    // 1. 纯决策逻辑：已登录同号复用隧道时不重启；未登录但刚拉起隧道必须重启；已绑定但磁盘未登录必须重启；切号必须重启
    assert!(!should_restart_running_app_on_launch(
        Some("acc-a"),
        Some("acc-a"),
        true,
        true,
        false
    ));
    assert!(should_restart_running_app_on_launch(
        Some("acc-a"),
        Some("acc-a"),
        false,
        false,
        true
    ));
    assert!(should_restart_running_app_on_launch(
        Some("acc-a"),
        Some("acc-a"),
        true,
        false,
        false
    ));
    assert!(should_restart_running_app_on_launch(
        Some("acc-b"),
        Some("acc-a"),
        false,
        true,
        false
    ));

    // 2. sync_or_capture + reset_active_account_session_vault 端到端闭环
    let tmp = tempfile::tempdir().expect("tempdir");
    let accounts_path = tmp.path().join("plugin-data/accounts.json");
    let dot_gemini_dir = tmp.path().join("dot-gemini");
    let app_support_dir = tmp.path().join("Library/Application Support/com.google.GeminiMacOS");
    let http_storages_dir = tmp.path().join("Library/HTTPStorages/com.google.GeminiMacOS");
    let fake_custom_app = tmp.path().join("NonExistentGemini.app");

    let prev_acc = set_gemini_accounts_path_for_tests(Some(accounts_path));
    let prev_dot = set_dot_gemini_dir_for_tests(Some(dot_gemini_dir));
    let prev_sup = set_gemini_app_support_dir_for_tests(Some(app_support_dir.clone()));
    let prev_http = set_gemini_http_storages_dir_for_tests(Some(http_storages_dir.clone()));
    let prev_stopped = set_force_gemini_stopped_for_tests(Some(true));

    let acc_a = make_native_account("acc-alpha", "alpha@example.com");
    save_gemini_state(&GeminiPluginState {
        active_account_id: Some(acc_a.id.clone()),
        mounted_app_account_id: Some(acc_a.id.clone()),
        accounts: vec![acc_a.clone()],
        custom_app_path: fake_custom_app.display().to_string(),
        launch_proxy_mode: "direct".to_string(),
        ..Default::default()
    })
    .unwrap();

    let live_cfg = app_support_dir.join("config");
    std::fs::create_dir_all(&live_cfg).unwrap();
    std::fs::write(live_cfg.join("account_config"), b"ENC_CFG").unwrap();
    std::fs::write(live_cfg.join("auth_user1"), b"ENC_AUTH").unwrap();

    let (live_ok, bound_email) = sync_or_capture_live_gemini_session();
    assert!(live_ok);
    assert_eq!(bound_email.as_deref(), Some("alpha@example.com"));
    assert!(account_has_bound_app_session(&acc_a.id, None));

    let reset_email = reset_active_account_session_vault().await.unwrap();
    assert_eq!(reset_email, "alpha@example.com");
    assert!(!account_has_bound_app_session(&acc_a.id, None));
    assert!(!has_authenticated_argo_config(&live_cfg));

    set_gemini_accounts_path_for_tests(prev_acc);
    set_dot_gemini_dir_for_tests(prev_dot);
    set_gemini_app_support_dir_for_tests(prev_sup);
    set_gemini_http_storages_dir_for_tests(prev_http);
    set_force_gemini_stopped_for_tests(prev_stopped);
}

#[tokio::test]
async fn real_gemini_app_root_account_config_and_data_user1_auth_hot_swap_two_accounts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let accounts_path = tmp.path().join("plugin-data/accounts.json");
    let dot_gemini_dir = tmp.path().join("dot-gemini");
    let app_support_dir = tmp.path().join("Library/Application Support/com.google.GeminiMacOS");
    let http_storages_dir = tmp.path().join("Library/HTTPStorages/com.google.GeminiMacOS");
    let fake_custom_app = tmp.path().join("NonExistentGemini.app");

    let prev_acc = set_gemini_accounts_path_for_tests(Some(accounts_path));
    let prev_dot = set_dot_gemini_dir_for_tests(Some(dot_gemini_dir));
    let prev_sup = set_gemini_app_support_dir_for_tests(Some(app_support_dir.clone()));
    let prev_http = set_gemini_http_storages_dir_for_tests(Some(http_storages_dir.clone()));
    let prev_stopped = set_force_gemini_stopped_for_tests(Some(true));

    // 创建全局应用设置（切号与重置绝对不可破坏）
    let data_dir = app_support_dir.join("Data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(data_dir.join("app-settings.store"), b"GLOBAL_APP_SETTINGS").unwrap();

    let acc_a = make_native_account("acc-alpha", "alpha@example.com");
    let acc_b = make_native_account("acc-beta", "beta@example.com");
    save_gemini_state(&GeminiPluginState {
        active_account_id: Some(acc_a.id.clone()),
        mounted_app_account_id: Some(acc_a.id.clone()),
        accounts: vec![acc_a.clone(), acc_b.clone()],
        custom_app_path: fake_custom_app.display().to_string(),
        launch_proxy_mode: "direct".to_string(),
        ..Default::default()
    })
    .unwrap();

    // 1. 模拟真实 Gemini.app 1.153.4.1690 为 alpha 写出 account_config + Data/user1/auth + per-user store
    let user1_dir = data_dir.join("user1");
    std::fs::create_dir_all(&user1_dir).unwrap();
    std::fs::create_dir_all(&http_storages_dir).unwrap();
    std::fs::write(app_support_dir.join("account_config"), b"ROOT_CFG_ALPHA").unwrap();
    std::fs::write(user1_dir.join("auth"), b"AEAD_AUTH_ALPHA_V1").unwrap();
    std::fs::write(user1_dir.join("AvatarService.store"), b"AVATAR_ALPHA").unwrap();
    std::fs::write(http_storages_dir.join("httpstorages.sqlite"), b"COOKIES_ALPHA").unwrap();

    let (live_ok, bound_email) = sync_or_capture_live_gemini_session();
    assert!(live_ok);
    assert_eq!(bound_email.as_deref(), Some("alpha@example.com"));
    assert!(account_has_bound_app_session(&acc_a.id, None));

    // 2. 切到未绑定的 beta：先归档 alpha，清空根 account_config 和 Data/user1/，但保留全局 app-settings.store
    let sw_b = switch_gemini_account(&acc_b.id, false).await.unwrap();
    assert!(!sw_b.app_session_restored);
    assert!(!app_support_dir.join("account_config").exists());
    assert!(!user1_dir.join("auth").exists());
    assert_eq!(
        std::fs::read(data_dir.join("app-settings.store")).unwrap(),
        b"GLOBAL_APP_SETTINGS"
    );

    // 3. 模拟 beta 在 Gemini.app 登录同样生成名为 user1 的目录 Data/user1/auth
    std::fs::create_dir_all(&user1_dir).unwrap();
    std::fs::write(app_support_dir.join("account_config"), b"ROOT_CFG_BETA").unwrap();
    std::fs::write(user1_dir.join("auth"), b"AEAD_AUTH_BETA_V1").unwrap();
    std::fs::write(user1_dir.join("AvatarService.store"), b"AVATAR_BETA").unwrap();
    std::fs::write(http_storages_dir.join("httpstorages.sqlite"), b"COOKIES_BETA").unwrap();

    // 4. 切回 alpha：必须把 beta 的 Data/user1/auth 归档到 beta 保险库，并完整恢复 alpha 的 Data/user1/auth！
    let sw_a = switch_gemini_account(&acc_a.id, false).await.unwrap();
    assert!(sw_a.app_session_restored);
    assert!(account_has_bound_app_session(&acc_b.id, None));
    assert_eq!(
        std::fs::read(app_support_dir.join("account_config")).unwrap(),
        b"ROOT_CFG_ALPHA"
    );
    assert_eq!(
        std::fs::read(user1_dir.join("auth")).unwrap(),
        b"AEAD_AUTH_ALPHA_V1"
    );
    assert_eq!(
        std::fs::read(user1_dir.join("AvatarService.store")).unwrap(),
        b"AVATAR_ALPHA"
    );
    assert_eq!(
        std::fs::read(http_storages_dir.join("httpstorages.sqlite")).unwrap(),
        b"COOKIES_ALPHA"
    );
    assert_eq!(
        std::fs::read(account_vault_dir(&acc_b.id).join("data/user1/auth")).unwrap(),
        b"AEAD_AUTH_BETA_V1"
    );
    assert_eq!(
        std::fs::read(data_dir.join("app-settings.store")).unwrap(),
        b"GLOBAL_APP_SETTINGS"
    );

    set_gemini_accounts_path_for_tests(prev_acc);
    set_dot_gemini_dir_for_tests(prev_dot);
    set_gemini_app_support_dir_for_tests(prev_sup);
    set_gemini_http_storages_dir_for_tests(prev_http);
    set_force_gemini_stopped_for_tests(prev_stopped);
}
