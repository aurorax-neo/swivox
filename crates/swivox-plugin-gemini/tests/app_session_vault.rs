//! `Gemini.app` 原生加密会话保险库（`app-sessions/<account_id>/`）自动捕获、首次登录清理隔离与多账号免登录热切测试。

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use swivox_core::antigravity::AntigravityTokenData;
use swivox_plugin_api::ProviderPlugin;
use swivox_plugin_gemini::GeminiProviderPlugin;
use swivox_plugin_gemini::accounts::{
    GeminiAccount, GeminiPluginState, capture_live_gemini_app_session_now, delete_gemini_account,
    load_gemini_state, reset_active_account_session_vault, save_gemini_state,
    set_dot_gemini_dir_for_tests, set_gemini_accounts_path_for_tests,
    should_restart_running_app_on_launch, switch_gemini_account,
    sync_or_capture_live_gemini_session, sync_or_capture_live_gemini_session_detailed,
};
use swivox_plugin_gemini::argo_crypt::{
    ArgoCredentialsKey, DEVICE_BIND_MODE_NONE, KEY_ID_CREDENTIALS, decode_stored_credential_data,
    decrypt_argo_credentials_container, encode_argo_keystore_for_tests,
    set_argo_keystore_bytes_for_tests,
};
use swivox_plugin_gemini::build_standard_gemini_accounts_snapshot;
use swivox_plugin_gemini::oauth::GEMINI_MACOS_CLIENT_KEY;
use swivox_plugin_gemini::process::set_force_gemini_stopped_for_tests;
use swivox_plugin_gemini::session_vault::{
    SessionPrepareOutcome, account_has_bound_app_session, account_vault_dir,
    effective_app_sessions_root, extract_jwt_sub, has_authenticated_argo_config,
    prepare_live_session_for_stopped_app, read_live_gemini_app_gaia_id,
    set_gemini_app_support_dir_for_tests, set_gemini_caches_dir_for_tests,
    set_gemini_http_storages_dir_for_tests, set_live_gemini_gaia_id_for_tests,
};

fn make_jwt_with_sub(sub: &str, email: &str) -> String {
    let hdr = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
    let body = URL_SAFE_NO_PAD.encode(format!(r#"{{"sub":"{sub}","email":"{email}"}}"#));
    format!("{hdr}.{body}.sig")
}

fn make_native_account_with_gaia(id: &str, email: &str, gaia_sub: Option<&str>) -> GeminiAccount {
    let mut acc = make_native_account(id, email);
    acc.token.id_token = gaia_sub.map(|s| make_jwt_with_sub(s, email));
    acc
}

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

#[test]
fn extract_jwt_sub_parses_google_id_token_and_rejects_invalid_inputs() {
    let jwt = make_jwt_with_sub("100000000000000000001", "alice@example.com");
    assert_eq!(
        extract_jwt_sub(Some(&jwt)).as_deref(),
        Some("100000000000000000001")
    );
    assert_eq!(extract_jwt_sub(None), None);
    assert_eq!(extract_jwt_sub(Some("not-a-jwt")), None);
    assert_eq!(extract_jwt_sub(Some("a.!!!.c")), None);
}

#[tokio::test]
async fn gaia_id_reconciles_misattributed_vault_prevents_wrong_signin_poisoning_and_cleans_switch()
{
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
    let prev_gaia = set_live_gemini_gaia_id_for_tests(Some(Some(
        "100000000000000000001".to_string(),
    )));

    let acc_a = make_native_account_with_gaia(
        "acc-alice",
        "alice@example.com",
        Some("100000000000000000001"),
    );
    let acc_b = make_native_account_with_gaia(
        "acc-bob",
        "bob@example.com",
        Some("100000000000000000002"),
    );

    // 精确复现线上错绑状态：active/mounted 都指向 B，且 B 的旧版保险库里错存了 A 的 Data/user1/auth（无 gaiaId）
    save_gemini_state(&GeminiPluginState {
        active_account_id: Some(acc_b.id.clone()),
        mounted_app_account_id: Some(acc_b.id.clone()),
        accounts: vec![acc_a.clone(), acc_b.clone()],
        custom_app_path: fake_custom_app.display().to_string(),
        launch_proxy_mode: "direct".to_string(),
        ..Default::default()
    })
    .unwrap();

    let live_user1 = app_support_dir.join("Data/user1");
    std::fs::create_dir_all(&live_user1).unwrap();
    std::fs::write(app_support_dir.join("account_config"), b"CFG_AURORA").unwrap();
    std::fs::write(live_user1.join("auth"), b"AEAD_AUTH_AURORA").unwrap();

    let wrong_b_vault = account_vault_dir(&acc_b.id);
    std::fs::create_dir_all(wrong_b_vault.join("data/user1")).unwrap();
    std::fs::write(wrong_b_vault.join("account_config"), b"CFG_AURORA").unwrap();
    std::fs::write(wrong_b_vault.join("data/user1/auth"), b"AEAD_AUTH_AURORA").unwrap();
    std::fs::write(
        wrong_b_vault.join("meta.json"),
        r#"{"accountId":"acc-bob","capturedAt":1,"authAliases":["user1"],"authHashes":[]}"#,
    )
    .unwrap();

    // 1. 核验同步：必须按实时 GAIA ID 自动自愈——归档给 A、清理 B 的误归属副本、纠正 mounted_app_account_id 为 A
    let report = sync_or_capture_live_gemini_session_detailed();
    assert!(report.live_authenticated);
    assert_eq!(report.active_account_email.as_deref(), Some("bob@example.com"));
    assert!(!report.active_account_bound);
    assert_eq!(report.live_owner_email.as_deref(), Some("alice@example.com"));
    assert!(!report.live_owner_matches_active);

    let st_healed = load_gemini_state();
    assert_eq!(st_healed.mounted_app_account_id.as_deref(), Some("acc-alice"));
    assert!(account_has_bound_app_session(&acc_a.id, Some(&st_healed)));
    assert!(!account_has_bound_app_session(&acc_b.id, Some(&st_healed)));
    assert!(!account_vault_dir(&acc_b.id).exists());

    let meta_a = std::fs::read_to_string(account_vault_dir(&acc_a.id).join("meta.json")).unwrap();
    assert!(meta_a.contains("100000000000000000001"), "meta_a={meta_a}");

    // 健康卡片必须明确提示「不一致」供前端 watcher 与用户直观感知
    let detect = GeminiProviderPlugin.detect_host_installation();
    let acc_card = detect
        .health_cards
        .iter()
        .find(|c| c.id == "gemini-accounts")
        .unwrap();
    assert_eq!(acc_card.status, "warn");
    assert!(acc_card.detail.contains("不一致"), "detail={}", acc_card.detail);

    // 2. 切到 B：必须保留 A 保险库、清空 live 文件与旧 GAIA 缓存、返回 NeedsInitialAppSignIn（而非恢复 A！）
    let sw_b = switch_gemini_account(&acc_b.id, false).await.unwrap();
    assert!(!sw_b.app_session_restored);
    assert!(!app_support_dir.join("account_config").exists());
    assert!(!live_user1.join("auth").exists());
    assert_eq!(read_live_gemini_app_gaia_id(), None);
    assert!(account_has_bound_app_session(&acc_a.id, None));

    // 3. 模拟用户在浏览器登录 B 时误选了 A 的 Google 账号：必须拦截，绝不污染 B 的保险库
    std::fs::create_dir_all(&live_user1).unwrap();
    std::fs::write(app_support_dir.join("account_config"), b"CFG_AURORA_V2").unwrap();
    std::fs::write(live_user1.join("auth"), b"AEAD_AUTH_AURORA_V2").unwrap();
    set_live_gemini_gaia_id_for_tests(Some(Some("100000000000000000001".to_string())));
    capture_live_gemini_app_session_now(true);

    let st_wrong_signin = load_gemini_state();
    assert_eq!(
        st_wrong_signin.mounted_app_account_id.as_deref(),
        Some("acc-alice")
    );
    assert!(!account_has_bound_app_session(&acc_b.id, Some(&st_wrong_signin)));
    assert_eq!(
        std::fs::read(account_vault_dir(&acc_a.id).join("data/user1/auth")).unwrap(),
        b"AEAD_AUTH_AURORA_V2"
    );

    // 4. 再次切到 B 并正确登录 B（GAIA 100000000000000000002）：两号均绑定成功且免登录自由热切
    let sw_b2 = switch_gemini_account(&acc_b.id, false).await.unwrap();
    assert!(!sw_b2.app_session_restored);
    std::fs::create_dir_all(&live_user1).unwrap();
    std::fs::write(app_support_dir.join("account_config"), b"CFG_MARQUES").unwrap();
    std::fs::write(live_user1.join("auth"), b"AEAD_AUTH_MARQUES").unwrap();
    set_live_gemini_gaia_id_for_tests(Some(Some("100000000000000000002".to_string())));
    capture_live_gemini_app_session_now(true);

    let st_both = load_gemini_state();
    assert!(account_has_bound_app_session(&acc_a.id, Some(&st_both)));
    assert!(account_has_bound_app_session(&acc_b.id, Some(&st_both)));

    let sw_a = switch_gemini_account(&acc_a.id, false).await.unwrap();
    assert!(sw_a.app_session_restored);
    assert_eq!(std::fs::read(live_user1.join("auth")).unwrap(), b"AEAD_AUTH_AURORA_V2");
    assert_eq!(read_live_gemini_app_gaia_id(), None);

    let sw_b_hot = switch_gemini_account(&acc_b.id, false).await.unwrap();
    assert!(sw_b_hot.app_session_restored);
    assert_eq!(std::fs::read(live_user1.join("auth")).unwrap(), b"AEAD_AUTH_MARQUES");

    // 5. 外部未添加 Google 账号（未知 GAIA）：备份至 _unassigned 且绝不误绑给 A 或 B
    std::fs::write(live_user1.join("auth"), b"AEAD_AUTH_STRANGER").unwrap();
    set_live_gemini_gaia_id_for_tests(Some(Some("999999999999999999999".to_string())));
    capture_live_gemini_app_session_now(false);
    let st_ext = load_gemini_state();
    assert_eq!(st_ext.mounted_app_account_id, None);
    assert_eq!(
        std::fs::read(effective_app_sessions_root().join("_unassigned/data/user1/auth")).unwrap(),
        b"AEAD_AUTH_STRANGER"
    );

    // 6. 损坏/GAIA 冲突的目标保险库必须在恢复前被剔除，禁止恢复错号
    std::fs::write(
        account_vault_dir(&acc_b.id).join("meta.json"),
        r#"{"accountId":"acc-bob","capturedAt":1,"authAliases":["user1"],"authHashes":[],"gaiaId":"100000000000000000001"}"#,
    )
    .unwrap();
    let mut st_corrupt = load_gemini_state();
    assert!(!account_has_bound_app_session(&acc_b.id, Some(&st_corrupt)));
    let prep_corrupt = prepare_live_session_for_stopped_app(&mut st_corrupt, &acc_b.id).unwrap();
    assert_eq!(prep_corrupt, SessionPrepareOutcome::NeedsInitialAppSignIn);
    assert!(!account_vault_dir(&acc_b.id).exists());

    // 7. 历史旧版未带 gaiaId 的保险库（即便当前客户端已退出登录）也必须被自动清理，防止潜伏错号恢复
    let legacy_unverified_b = account_vault_dir(&acc_b.id);
    std::fs::create_dir_all(legacy_unverified_b.join("data/user1")).unwrap();
    std::fs::write(legacy_unverified_b.join("account_config"), b"LEGACY_CFG").unwrap();
    std::fs::write(legacy_unverified_b.join("data/user1/auth"), b"LEGACY_WRONG_AUTH").unwrap();
    std::fs::write(
        legacy_unverified_b.join("meta.json"),
        r#"{"accountId":"acc-bob","capturedAt":1,"authAliases":["user1"],"authHashes":["deadbeef"]}"#,
    )
    .unwrap();
    set_live_gemini_gaia_id_for_tests(Some(None));
    assert!(!account_has_bound_app_session(&acc_b.id, Some(&st_corrupt)));
    let report_offline = sync_or_capture_live_gemini_session_detailed();
    assert!(!report_offline.live_authenticated);
    assert!(!legacy_unverified_b.exists());

    set_live_gemini_gaia_id_for_tests(prev_gaia);
    set_gemini_accounts_path_for_tests(prev_acc);
    set_dot_gemini_dir_for_tests(prev_dot);
    set_gemini_app_support_dir_for_tests(prev_sup);
    set_gemini_http_storages_dir_for_tests(prev_http);
    set_force_gemini_stopped_for_tests(prev_stopped);
}

#[tokio::test]
async fn direct_keychain_argo_injection_switches_two_unbound_accounts_without_browser_signin() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let accounts_path = tmp.path().join("plugin-data/accounts.json");
    let dot_gemini_dir = tmp.path().join("dot-gemini");
    let app_support_dir = tmp.path().join("Library/Application Support/com.google.GeminiMacOS");
    let http_storages_dir = tmp.path().join("Library/HTTPStorages/com.google.GeminiMacOS");
    let fake_custom_app = tmp.path().join("NonExistentGemini.app");

    let key_bytes = [0x5au8; 32];
    let ks_raw = encode_argo_keystore_for_tests(&[(KEY_ID_CREDENTIALS, 3, &key_bytes)]);
    let creds_key = ArgoCredentialsKey {
        version: 3,
        key: key_bytes,
    };

    let prev_acc = set_gemini_accounts_path_for_tests(Some(accounts_path));
    let prev_dot = set_dot_gemini_dir_for_tests(Some(dot_gemini_dir));
    let prev_sup = set_gemini_app_support_dir_for_tests(Some(app_support_dir.clone()));
    let prev_http = set_gemini_http_storages_dir_for_tests(Some(http_storages_dir.clone()));
    let prev_stopped = set_force_gemini_stopped_for_tests(Some(true));
    let prev_gaia = set_live_gemini_gaia_id_for_tests(Some(None));
    let prev_ks = set_argo_keystore_bytes_for_tests(Some(Some(ks_raw)));

    let acc_a = make_native_account_with_gaia(
        "acc-alice",
        "alice@example.com",
        Some("100000000000000000001"),
    );
    let acc_b = make_native_account_with_gaia(
        "acc-bob",
        "bob@example.com",
        Some("100000000000000000002"),
    );
    let acc_c = make_native_account_with_gaia(
        "acc-charlie",
        "charlie@example.com",
        Some("100000000000000000003"),
    );

    save_gemini_state(&GeminiPluginState {
        active_account_id: Some(acc_a.id.clone()),
        mounted_app_account_id: None,
        accounts: vec![acc_a.clone(), acc_b.clone(), acc_c.clone()],
        custom_app_path: fake_custom_app.display().to_string(),
        launch_proxy_mode: "direct".to_string(),
        ..Default::default()
    })
    .unwrap();

    // 1. 两个账号均未曾登录过 Gemini.app，UI 应展示「支持一键钥匙串直写热切」
    let snap0 = build_standard_gemini_accounts_snapshot();
    assert!(
        snap0.accounts[0]
            .extra_meta
            .iter()
            .any(|m| m.contains("支持一键钥匙串直写热切")),
        "extra_meta={:?}",
        snap0.accounts[0].extra_meta
    );

    // 2. 直接切到 A：自动通过 ArgoLib AES-256-GCM 写入 account_config(18B) + Data/user1/auth 并归档保险库
    let sw_a = switch_gemini_account(&acc_a.id, false).await.unwrap();
    assert!(sw_a.app_session_restored);
    assert_eq!(std::fs::read(app_support_dir.join("account_config")).unwrap().len(), 18);
    let ct_a = std::fs::read(app_support_dir.join("Data/user1/auth")).unwrap();
    let pt_a = decrypt_argo_credentials_container(&creds_key, &ct_a).unwrap();
    let cred_a = decode_stored_credential_data(&pt_a).unwrap();
    assert_eq!(cred_a.gaia_id, "100000000000000000001");
    assert_eq!(cred_a.email, "alice@example.com");
    assert_eq!(cred_a.refresh_token, "1//0g_rt_acc-alice");
    assert!(cred_a.is_fst);
    assert_eq!(cred_a.device_bind_mode, DEVICE_BIND_MODE_NONE);
    assert!(account_has_bound_app_session(&acc_a.id, None));

    // 3. 直接切到未绑定过的 B：自动直写 B 的加密凭据，零浏览器重登
    let sw_b = switch_gemini_account(&acc_b.id, false).await.unwrap();
    assert!(sw_b.app_session_restored);
    let ct_b = std::fs::read(app_support_dir.join("Data/user1/auth")).unwrap();
    let pt_b = decrypt_argo_credentials_container(&creds_key, &ct_b).unwrap();
    let cred_b = decode_stored_credential_data(&pt_b).unwrap();
    assert_eq!(cred_b.gaia_id, "100000000000000000002");
    assert_eq!(cred_b.email, "bob@example.com");
    assert_eq!(cred_b.refresh_token, "1//0g_rt_acc-bob");
    assert!(account_has_bound_app_session(&acc_b.id, None));

    // 4. 即使后续不再访问钥匙串，已归档的 A 与 B 之间仍可直接从保险库免弹窗热切
    set_argo_keystore_bytes_for_tests(Some(None));
    let sw_a_again = switch_gemini_account(&acc_a.id, false).await.unwrap();
    assert!(sw_a_again.app_session_restored);
    let ct_a2 = std::fs::read(app_support_dir.join("Data/user1/auth")).unwrap();
    let cred_a2 =
        decode_stored_credential_data(&decrypt_argo_credentials_container(&creds_key, &ct_a2).unwrap())
            .unwrap();
    assert_eq!(cred_a2.email, "alice@example.com");

    // 5. 若钥匙串拒绝访问且目标 C 无保险库：优雅回退到干净的首次登录状态，不崩溃不残留 A 凭据
    let sw_c = switch_gemini_account(&acc_c.id, false).await.unwrap();
    assert!(!sw_c.app_session_restored);
    assert!(!app_support_dir.join("Data/user1/auth").exists());
    assert!(!app_support_dir.join("account_config").exists());

    set_argo_keystore_bytes_for_tests(prev_ks);
    set_live_gemini_gaia_id_for_tests(prev_gaia);
    set_gemini_accounts_path_for_tests(prev_acc);
    set_dot_gemini_dir_for_tests(prev_dot);
    set_gemini_app_support_dir_for_tests(prev_sup);
    set_gemini_http_storages_dir_for_tests(prev_http);
    set_force_gemini_stopped_for_tests(prev_stopped);
}

#[tokio::test]
async fn account_switch_clears_per_user_chat_cache_while_preserving_logs_and_updates() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let accounts_path = tmp.path().join("plugin-data/accounts.json");
    let dot_gemini_dir = tmp.path().join("dot-gemini");
    let app_support_dir = tmp.path().join("Library/Application Support/com.google.GeminiMacOS");
    let http_storages_dir = tmp.path().join("Library/HTTPStorages/com.google.GeminiMacOS");
    let caches_dir = tmp.path().join("Library/Caches/com.google.GeminiMacOS");
    let fake_custom_app = tmp.path().join("NonExistentGemini.app");

    let key_bytes = [0x66u8; 32];
    let ks_raw = encode_argo_keystore_for_tests(&[(KEY_ID_CREDENTIALS, 1, &key_bytes)]);

    let prev_acc = set_gemini_accounts_path_for_tests(Some(accounts_path));
    let prev_dot = set_dot_gemini_dir_for_tests(Some(dot_gemini_dir));
    let prev_sup = set_gemini_app_support_dir_for_tests(Some(app_support_dir.clone()));
    let prev_http = set_gemini_http_storages_dir_for_tests(Some(http_storages_dir));
    let prev_caches = set_gemini_caches_dir_for_tests(Some(caches_dir.clone()));
    let prev_stopped = set_force_gemini_stopped_for_tests(Some(true));
    let prev_gaia = set_live_gemini_gaia_id_for_tests(Some(None));
    let prev_ks = set_argo_keystore_bytes_for_tests(Some(Some(ks_raw)));

    let acc_a = make_native_account_with_gaia(
        "acc-cache-a",
        "cache-a@example.com",
        Some("100000000000000000011"),
    );
    let acc_b = make_native_account_with_gaia(
        "acc-cache-b",
        "cache-b@example.com",
        Some("100000000000000000022"),
    );

    save_gemini_state(&GeminiPluginState {
        active_account_id: Some(acc_a.id.clone()),
        mounted_app_account_id: None,
        accounts: vec![acc_a.clone(), acc_b.clone()],
        custom_app_path: fake_custom_app.display().to_string(),
        launch_proxy_mode: "direct".to_string(),
        ..Default::default()
    })
    .unwrap();

    // 模拟 Gemini.app 运行后残留的 per-user ChatInfo2.store 缓存，以及不可触碰的 Logs/ 与 Updates/
    std::fs::create_dir_all(caches_dir.join("Gemini/user1")).unwrap();
    std::fs::write(caches_dir.join("Gemini/user1/ChatInfo2.store"), b"account-a-chats").unwrap();
    std::fs::write(caches_dir.join("Gemini/user1/ChatInfo2.store-wal"), b"wal").unwrap();
    std::fs::create_dir_all(caches_dir.join("Logs")).unwrap();
    std::fs::write(caches_dir.join("Logs/diagnostic.log"), b"keep-log").unwrap();

    let sw = switch_gemini_account(&acc_b.id, false).await.unwrap();
    assert!(sw.app_session_restored);
    assert!(
        !caches_dir.join("Gemini/user1/ChatInfo2.store").exists(),
        "切号必须清理上一账号的 user1/ChatInfo2.store 缓存"
    );
    assert!(
        caches_dir.join("Logs/diagnostic.log").is_file(),
        "切号绝不可误删 Caches/Logs 诊断日志"
    );

    set_argo_keystore_bytes_for_tests(prev_ks);
    set_live_gemini_gaia_id_for_tests(prev_gaia);
    set_gemini_accounts_path_for_tests(prev_acc);
    set_dot_gemini_dir_for_tests(prev_dot);
    set_gemini_app_support_dir_for_tests(prev_sup);
    set_gemini_http_storages_dir_for_tests(prev_http);
    set_gemini_caches_dir_for_tests(prev_caches);
    set_force_gemini_stopped_for_tests(prev_stopped);
}
