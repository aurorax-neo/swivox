use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

static ASYNC_OAUTH_TEST_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

async fn lock_oauth_test() -> tokio::sync::MutexGuard<'static, ()> {
    ASYNC_OAUTH_TEST_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

use swivox_core::antigravity::AntigravityTokenData;
use swivox_core::network_proxies::{NetworkProxyConfig, ProxyNodeEntry};
use swivox_plugin_gemini::accounts::{
    GeminiAccount, GeminiAccountEditInput, GeminiPluginState, effective_proxy_for_gemini_account,
    save_gemini_state, set_gemini_accounts_path_for_tests, update_gemini_account,
};
use swivox_plugin_gemini::oauth::{
    GEMINI_MACOS_CLIENT_KEY, GEMINI_MACOS_FST_SCOPE, GEMINI_MACOS_OAUTH_CLIENT_ID,
    cancel_native_gemini_oauth, complete_native_gemini_manual_callback,
    refresh_native_gemini_access_token, set_gemini_app_path_for_tests,
    set_google_token_endpoint_for_tests, start_native_gemini_oauth_with_hint,
};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

const SYNTHETIC_SECRET: &str = "GOCSPX-SyntheticUnitTestSecret01234";

fn write_synthetic_gemini_app_bundle(root: &Path, xor_key: u8) -> std::path::PathBuf {
    let app_dir = root.join("Gemini.app");
    let macos_dir = app_dir.join("Contents/MacOS");
    std::fs::create_dir_all(&macos_dir).unwrap();

    let mut binary = vec![0u8; 256];
    // Simulate Swift static ContiguousArray header (count = 35 at offset - 16) + XOR-encoded 35-byte GOCSPX- secret
    let header_off = 64usize;
    binary[header_off + 16..header_off + 24].copy_from_slice(&(35u64).to_le_bytes());
    let secret_bytes = SYNTHETIC_SECRET.as_bytes();
    assert_eq!(secret_bytes.len(), 35);
    for (idx, b) in secret_bytes.iter().enumerate() {
        binary[header_off + 32 + idx] = b ^ xor_key;
    }
    // Also embed the expected client_id string
    let cid_bytes = GEMINI_MACOS_OAUTH_CLIENT_ID.as_bytes();
    binary[160..160 + cid_bytes.len()].copy_from_slice(cid_bytes);

    let exe_path = macos_dir.join("Gemini");
    std::fs::write(&exe_path, binary).unwrap();
    app_dir
}

async fn spawn_strict_google_token_server(expected_secret: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = vec![0u8; 8192];
            let Ok(n) = sock.read(&mut buf).await else {
                continue;
            };
            let raw = String::from_utf8_lossy(&buf[..n]);
            let body_part = raw
                .split("\r\n\r\n")
                .nth(1)
                .unwrap_or_default();
            let form: HashMap<String, String> =
                url::form_urlencoded::parse(body_part.as_bytes())
                    .into_owned()
                    .collect();

            let (status, json_body) = match form.get("client_secret").map(String::as_str) {
                None | Some("") => (
                    "400 Bad Request",
                    r#"{"error":"invalid_request","error_description":"client_secret is missing."}"#,
                ),
                Some(sec) if sec != expected_secret => (
                    "401 Unauthorized",
                    r#"{"error":"invalid_client","error_description":"The provided client secret is invalid."}"#,
                ),
                Some(_) => {
                    if form.get("grant_type").map(String::as_str) == Some("authorization_code") {
                        if form.get("code").map(String::as_str) == Some("valid_auth_code") {
                            (
                                "200 OK",
                                r#"{"access_token":"ya29.mock_ok","refresh_token":"1//0g_mock_rt","expires_in":3600}"#,
                            )
                        } else {
                            (
                                "400 Bad Request",
                                r#"{"error":"invalid_grant","error_description":"Bad Request"}"#,
                            )
                        }
                    } else {
                        (
                            "200 OK",
                            r#"{"access_token":"ya29.refreshed_ok","expires_in":3600}"#,
                        )
                    }
                }
            };

            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json_body}",
                json_body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    format!("http://{addr}/token")
}

#[tokio::test]
async fn refresh_and_oauth_token_exchange_extract_xor_client_secret_from_bundle() {
    let _guard = lock_oauth_test().await;
    let tmp = TempDir::new().unwrap();
    let fake_app = write_synthetic_gemini_app_bundle(tmp.path(), 0x5A);
    let token_url = spawn_strict_google_token_server(SYNTHETIC_SECRET).await;

    let prev_url = set_google_token_endpoint_for_tests(Some(token_url));
    let prev_app = set_gemini_app_path_for_tests(Some(fake_app));

    let refresh_res = refresh_native_gemini_access_token("1//0g-test-refresh", Some("direct")).await;
    set_google_token_endpoint_for_tests(prev_url);
    set_gemini_app_path_for_tests(prev_app);

    let tokens = refresh_res.expect("refresh must send extracted client_secret and succeed");
    assert_eq!(tokens.access_token, "ya29.refreshed_ok");
    assert_eq!(tokens.refresh_token, "1//0g-test-refresh");
}

#[tokio::test]
async fn failed_manual_callback_does_not_destroy_active_oauth_session() {
    let _guard = lock_oauth_test().await;
    let tmp = TempDir::new().unwrap();
    let fake_app = write_synthetic_gemini_app_bundle(tmp.path(), 0x33);
    let token_url = spawn_strict_google_token_server(SYNTHETIC_SECRET).await;

    let prev_url = set_google_token_endpoint_for_tests(Some(token_url));
    let prev_app = set_gemini_app_path_for_tests(Some(fake_app));

    let sess = start_native_gemini_oauth_with_hint(Some("test@example.com"))
        .await
        .expect("start oauth");
    let parsed_auth = Url::parse(&sess.verification_uri).unwrap();
    let auth_q: HashMap<String, String> = parsed_auth.query_pairs().into_owned().collect();
    let state = auth_q.get("state").expect("oauth state").clone();

    // First manual paste uses an invalid/expired code -> token endpoint returns 400 invalid_grant
    let bad_cb = format!("{}?code=expired_bad_code&state={state}", sess.callback_url);
    let first_err = complete_native_gemini_manual_callback(&bad_cb, Some("direct"))
        .await
        .expect_err("expired code should fail");
    assert!(
        first_err.to_string().contains("invalid_grant"),
        "expected invalid_grant (proving client_secret was sent), got: {first_err}"
    );

    // Second manual paste with the right code MUST still find the pending session alive (not wiped by first failure!)
    let retry_cb = format!("{}?code=expired_bad_code_2&state={state}", sess.callback_url);
    let second_err = complete_native_gemini_manual_callback(&retry_cb, Some("direct"))
        .await
        .expect_err("retry should reach token exchange, not 'session missing'");
    assert!(
        second_err.to_string().contains("invalid_grant"),
        "pending session was prematurely destroyed on first failure: {second_err}"
    );

    cancel_native_gemini_oauth();
    set_google_token_endpoint_for_tests(prev_url);
    set_gemini_app_path_for_tests(prev_app);
}

#[test]
fn update_gemini_account_preserves_and_resolves_proxy_pool_node_mode() {
    let tmp = TempDir::new().unwrap();
    let acc_file = tmp.path().join("accounts.json");
    let proxy_file = tmp.path().join("network-proxies.json");

    let prev_acc = set_gemini_accounts_path_for_tests(Some(acc_file));
    let prev_px = swivox_core::network_proxies::set_network_proxies_path_for_tests(Some(
        proxy_file.clone(),
    ));

    let mut px_cfg = NetworkProxyConfig::default();
    px_cfg.nodes.push(ProxyNodeEntry {
        id: "px_clash".to_string(),
        name: "Clash Local".to_string(),
        url: "http://127.0.0.1:7890".to_string(),
        note: None,
    });
    std::fs::write(&proxy_file, serde_json::to_vec_pretty(&px_cfg).unwrap()).unwrap();

    let state = GeminiPluginState {
        active_account_id: Some("acc-1".to_string()),
        accounts: vec![GeminiAccount {
            id: "acc-1".to_string(),
            email: "user@example.com".to_string(),
            name: None,
            label: None,
            token: AntigravityTokenData {
                access_token: "ya29.x".to_string(),
                refresh_token: "1//0g.x".to_string(),
                expiry_timestamp: 1999999999,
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
            created_at: 1,
            last_used: 1,
        }],
        ..Default::default()
    };
    save_gemini_state(&state).unwrap();

    let updated = update_gemini_account(GeminiAccountEditInput {
        account_id: "acc-1".to_string(),
        label: Some("Pro".to_string()),
        proxy_mode: "node:px_clash".to_string(),
        egress_proxy_url: None,
        disabled: false,
    })
    .unwrap();

    let resolved = effective_proxy_for_gemini_account(Some(&updated), &state).unwrap();

    set_gemini_accounts_path_for_tests(prev_acc);
    swivox_core::network_proxies::set_network_proxies_path_for_tests(prev_px);

    assert_eq!(updated.proxy_mode, "node:px_clash");
    assert_eq!(resolved.as_deref(), Some("http://127.0.0.1:7890"));
}

#[test]
fn extracts_xor_secret_from_synthetic_macho64_data_const_segment() {
    let tmp = TempDir::new().unwrap();
    let app_dir = tmp.path().join("MachOGemini.app");
    let macos_dir = app_dir.join("Contents/MacOS");
    std::fs::create_dir_all(&macos_dir).unwrap();

    // Build a minimal valid 64-bit Mach-O header (0xFEEDFACF) with one LC_SEGMENT_64 ("__DATA_CONST")
    // pointing at offset 512, length 128, while placing decoy noise outside __DATA_CONST.
    let mut macho = vec![0u8; 1024];
    macho[0..4].copy_from_slice(&0xFEED_FACFu32.to_le_bytes());
    macho[4..8].copy_from_slice(&0x0100_000Cu32.to_le_bytes()); // CPU_TYPE_ARM64
    macho[16..20].copy_from_slice(&1u32.to_le_bytes()); // ncmds = 1
    macho[20..24].copy_from_slice(&72u32.to_le_bytes()); // sizeofcmds = 72

    let cmd_off = 32usize;
    macho[cmd_off..cmd_off + 4].copy_from_slice(&0x19u32.to_le_bytes()); // LC_SEGMENT_64
    macho[cmd_off + 4..cmd_off + 8].copy_from_slice(&72u32.to_le_bytes()); // cmdsize = 72
    macho[cmd_off + 8..cmd_off + 20].copy_from_slice(b"__DATA_CONST");
    macho[cmd_off + 40..cmd_off + 48].copy_from_slice(&512u64.to_le_bytes()); // fileoff = 512
    macho[cmd_off + 48..cmd_off + 56].copy_from_slice(&128u64.to_le_bytes()); // filesize = 128

    // Put XOR-encoded secret inside __DATA_CONST at 512 + 32
    macho[512 + 16..512 + 24].copy_from_slice(&35u64.to_le_bytes());
    for (idx, &b) in SYNTHETIC_SECRET.as_bytes().iter().enumerate() {
        macho[512 + 32 + idx] = b ^ 0xA7;
    }

    std::fs::write(macos_dir.join("Gemini"), macho).unwrap();

    let prev = set_gemini_app_path_for_tests(Some(app_dir));
    let resolved = swivox_plugin_gemini::oauth::resolve_gemini_macos_oauth_client(None);
    set_gemini_app_path_for_tests(prev);

    let client = resolved.expect("extract from Mach-O __DATA_CONST");
    assert_eq!(client.client_id, GEMINI_MACOS_OAUTH_CLIENT_ID);
    assert_eq!(client.client_secret, SYNTHETIC_SECRET);
}

#[tokio::test]
async fn start_oauth_requests_fst_flexible_api_and_refresh_falls_back_on_legacy_invalid_scope() {
    let _guard = lock_oauth_test().await;
    let tmp = TempDir::new().unwrap();
    let fake_app = write_synthetic_gemini_app_bundle(tmp.path(), 0x42);

    // 1. 验证浏览器授权 URL 严格对齐 Gemini.app PROD (`enable_fst = true`)：请求 flexible-api 且不携带 include_granted_scopes
    let prev_app = set_gemini_app_path_for_tests(Some(fake_app));
    let sess = start_native_gemini_oauth_with_hint(Some("fst@example.com"))
        .await
        .expect("start fst oauth");
    let parsed_auth = Url::parse(&sess.verification_uri).unwrap();
    assert_eq!(parsed_auth.path(), "/o/oauth2/auth");
    let auth_q: HashMap<String, String> = parsed_auth.query_pairs().into_owned().collect();
    assert_eq!(
        auth_q.get("scope").map(String::as_str),
        Some(GEMINI_MACOS_FST_SCOPE)
    );
    assert!(!auth_q.contains_key("include_granted_scopes"));
    assert_eq!(
        auth_q.get("login_hint").map(String::as_str),
        Some("fst@example.com")
    );
    cancel_native_gemini_oauth();

    // 2. 验证 refresh_token 刷新默认附带 18 项原生作用域（兼容 FST），且遇到旧版子集 token 返回 invalid_scope 时自动无 scope 回退成功
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen_scopes = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Option<String>>::new()));
    let seen_clone = seen_scopes.clone();
    tokio::spawn(async move {
        for _ in 0..3 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 8192];
            let Ok(n) = sock.read(&mut buf).await else {
                continue;
            };
            let raw = String::from_utf8_lossy(&buf[..n]);
            let body_part = raw.split("\r\n\r\n").nth(1).unwrap_or_default();
            let form: HashMap<String, String> = url::form_urlencoded::parse(body_part.as_bytes())
                .into_owned()
                .collect();
            let scope_opt = form.get("scope").cloned();
            seen_clone.lock().unwrap().push(scope_opt.clone());

            let (status, json_body) = match (
                form.get("refresh_token").map(String::as_str),
                scope_opt.as_deref(),
            ) {
                (Some("1//0g_legacy_subset"), Some(_)) => (
                    "400 Bad Request",
                    r#"{"error":"invalid_scope","error_description":"Some requested scopes were invalid."}"#,
                ),
                (Some("1//0g_legacy_subset"), None) => (
                    "200 OK",
                    r#"{"access_token":"ya29.legacy_fallback_ok","expires_in":3600}"#,
                ),
                (Some("1//0g_fst_rt"), Some(sc)) if sc.contains("auth/gemini") && sc.contains("userinfo.email") => (
                    "200 OK",
                    r#"{"access_token":"ya29.fst_downscoped_ok","id_token":"eyJ.eyJzdWIiOiIxMjMifQ.sig","expires_in":3600}"#,
                ),
                _ => (
                    "400 Bad Request",
                    r#"{"error":"invalid_request"}"#,
                ),
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json_body}",
                json_body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });

    let prev_url = set_google_token_endpoint_for_tests(Some(format!("http://{addr}/token")));

    let fst_out = refresh_native_gemini_access_token("1//0g_fst_rt", Some("direct"))
        .await
        .expect("FST refresh with 18 scopes must succeed");
    assert_eq!(fst_out.access_token, "ya29.fst_downscoped_ok");
    assert!(fst_out.id_token.is_some());

    let legacy_out = refresh_native_gemini_access_token("1//0g_legacy_subset", Some("direct"))
        .await
        .expect("legacy token must succeed via no-scope fallback on invalid_scope");
    assert_eq!(legacy_out.access_token, "ya29.legacy_fallback_ok");

    set_google_token_endpoint_for_tests(prev_url);
    set_gemini_app_path_for_tests(prev_app);

    let recorded = seen_scopes.lock().unwrap();
    assert_eq!(recorded.len(), 3);
    assert!(recorded[0].as_deref().is_some_and(|s| s.contains("auth/gemini")));
    assert!(recorded[1].is_some());
    assert!(recorded[2].is_none());
}

