use std::sync::Arc;

use serde_json::{Value, json};
use swivox_plugin_api::{
    HostClientDetection, JsonRpcResponse, PluginCacheRootSpec, PluginLamplighterAccount,
    PluginPackageManifest, PluginRuntimeContext, PluginRuntimeSummary, StandardAccountsSnapshot,
    run_stdio_rpc_with_io,
};
use swivox_plugin_gemini::GeminiStdioRpcHandler;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[test]
fn gemini_plugin_json_manifest_is_valid_and_declares_standard_ui_features() {
    let raw = include_str!("../plugin.json");
    let manifest: PluginPackageManifest = serde_json::from_str(raw).expect("parse gemini plugin.json");
    manifest.validate().expect("validate gemini plugin.json");
    assert_eq!(manifest.id, "gemini");
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.version, "0.3.3");
    assert!(manifest.features.accounts.is_some());
    assert!(manifest.features.mcp);
    assert!(manifest.features.skills);
    assert_eq!(
        manifest
            .features
            .lamplighter
            .as_ref()
            .map(|l| l.client_id.as_str()),
        Some("gemini")
    );
}

#[tokio::test]
async fn gemini_stdio_rpc_migrates_legacy_accounts_and_serves_standard_snapshots() {
    let tmp = TempDir::new().unwrap();
    let swivox_dir = tmp.path().join("swivox");
    let legacy_dir = swivox_dir.join("plugins/gemini");
    let data_dir = swivox_dir.join("plugins/data/gemini");
    let plugin_dir = swivox_dir.join("plugins/installed/gemini");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::create_dir_all(&plugin_dir).unwrap();

    // 写入旧版 v0.2.5 ~/.swivox/plugins/gemini/accounts.json，验证首次通过 --data-dir 启动时自动无损迁移
    std::fs::write(
        legacy_dir.join("accounts.json"),
        r#"{
            "activeAccountId": "gem-1",
            "accounts": [{
                "id": "gem-1",
                "email": "robin@google.com",
                "label": "主力 Gemini",
                "token": {
                    "accessToken": "ya29.robin",
                    "refreshToken": "1//0g-robin",
                    "expiryTimestamp": 1999999999,
                    "oauthClientKey": "gemini_macos"
                },
                "quota": {
                    "subscriptionTier": "PRO",
                    "fiveHour": { "remainingPercent": 75.0, "usedPercent": 25.0, "resetAt": 1900018000 },
                    "weekly": { "remainingPercent": 90.0, "usedPercent": 10.0, "resetAt": 1900600000 }
                }
            }]
        }"#,
    )
    .unwrap();

    let (client_io, server_io) = tokio::io::duplex(65536);
    let (srv_r, srv_w) = tokio::io::split(server_io);
    let (cli_r, mut cli_w) = tokio::io::split(client_io);

    let ctx = PluginRuntimeContext {
        plugin_dir,
        data_dir: data_dir.clone(),
        swivox_dir,
    };
    let srv_task = tokio::spawn(async move {
        run_stdio_rpc_with_io(Arc::new(GeminiStdioRpcHandler), ctx, srv_r, srv_w)
            .await
            .unwrap();
    });

    let mut lines = BufReader::new(cli_r).lines();

    async fn rpc_call(
        w: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
        r: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        id: u64,
        method: &str,
        params: Value,
    ) -> Value {
        let mut frame = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .unwrap();
        frame.push(b'\n');
        w.write_all(&frame).await.unwrap();
        w.flush().await.unwrap();
        let line = r.next_line().await.unwrap().expect("rpc line");
        let resp: JsonRpcResponse = serde_json::from_str(&line).expect("parse rpc response");
        if let Some(err) = resp.error {
            panic!("RPC {method} error: {}", err.message);
        }
        resp.result.unwrap_or(Value::Null)
    }

    let snap_val = rpc_call(&mut cli_w, &mut lines, 1, "accounts.snapshot", json!({})).await;
    let snap: StandardAccountsSnapshot = serde_json::from_value(snap_val).unwrap();
    assert_eq!(snap.active_account_id.as_deref(), Some("gem-1"));
    assert_eq!(snap.accounts.len(), 1);
    assert_eq!(snap.accounts[0].email, "robin@google.com");
    assert!(!snap.accounts[0].needs_reauth);
    assert_eq!(snap.accounts[0].quota_groups.len(), 1);
    assert_eq!(snap.accounts[0].quota_groups[0].windows.len(), 2);
    assert!(data_dir.join("accounts.json").is_file());

    let summary: PluginRuntimeSummary = serde_json::from_value(
        rpc_call(&mut cli_w, &mut lines, 2, "host.runtime_summary", json!({})).await,
    )
    .unwrap();
    assert_eq!(summary.account_or_profile_count, 1);
    assert_eq!(summary.active_label.as_deref(), Some("主力 Gemini"));

    let _det: HostClientDetection = serde_json::from_value(
        rpc_call(&mut cli_w, &mut lines, 3, "host.detect", json!({})).await,
    )
    .unwrap();

    let ll_accs: Vec<PluginLamplighterAccount> = serde_json::from_value(
        rpc_call(&mut cli_w, &mut lines, 4, "lamplighter.accounts", json!({})).await,
    )
    .unwrap();
    assert_eq!(ll_accs.len(), 1);
    assert_eq!(ll_accs[0].client_id, "gemini");
    assert_eq!(ll_accs[0].email, "robin@google.com");

    let roots: Vec<PluginCacheRootSpec> = serde_json::from_value(
        rpc_call(&mut cli_w, &mut lines, 5, "host.cache_roots", json!({})).await,
    )
    .unwrap();
    assert!(!roots.is_empty());

    let _ = rpc_call(&mut cli_w, &mut lines, 6, "lifecycle.shutdown", json!({})).await;
    drop(cli_w);
    srv_task.await.unwrap();
}

#[test]
fn bind_runtime_data_dirs_recovers_legacy_accounts_when_data_dir_has_empty_accounts_stub() {
    let tmp = TempDir::new().unwrap();
    let swivox_dir = tmp.path().join("swivox");
    let legacy_dir = swivox_dir.join("plugins/gemini");
    let data_dir = swivox_dir.join("plugins/data/gemini");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();

    // Empty stub created before migration
    std::fs::write(data_dir.join("accounts.json"), r#"{"accounts":[]}"#).unwrap();
    // Real user accounts still in legacy path
    std::fs::write(
        legacy_dir.join("accounts.json"),
        r#"{
            "activeAccountId": "gem-legacy",
            "accounts": [{
                "id": "gem-legacy",
                "email": "legacy@google.com",
                "token": {
                    "accessToken": "ya29.x",
                    "refreshToken": "1//0g.x",
                    "expiryTimestamp": 1999999999,
                    "oauthClientKey": "antigravity"
                }
            }]
        }"#,
    )
    .unwrap();

    swivox_plugin_gemini::accounts::bind_runtime_data_dirs(&data_dir, &swivox_dir);
    let migrated: serde_json::Value =
        serde_json::from_slice(&std::fs::read(data_dir.join("accounts.json")).unwrap()).unwrap();
    assert_eq!(
        migrated["accounts"].as_array().map(Vec::len),
        Some(1),
        "empty accounts.json stub in data_dir must not shadow non-empty legacy accounts.json"
    );
}
