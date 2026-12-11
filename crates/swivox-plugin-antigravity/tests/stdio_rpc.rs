use std::sync::Arc;

use serde_json::{Value, json};
use swivox_plugin_antigravity::AntigravityStdioRpcHandler;
use swivox_plugin_api::{
    HostClientDetection, JsonRpcResponse, PluginCacheRootSpec, PluginLamplighterAccount,
    PluginPackageManifest, PluginRuntimeContext, PluginRuntimeSummary, StandardAccountsSnapshot,
    run_stdio_rpc_with_io,
};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[test]
fn antigravity_plugin_json_manifest_is_valid_and_declares_dual_targets_and_ignition() {
    let raw = include_str!("../plugin.json");
    let manifest: PluginPackageManifest =
        serde_json::from_str(raw).expect("parse antigravity plugin.json");
    manifest.validate().expect("validate antigravity plugin.json");
    assert_eq!(manifest.id, "antigravity");
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.version, "0.3.0");
    assert_eq!(manifest.features.launch_targets.len(), 2);
    let ll = manifest.features.lamplighter.expect("lamplighter spec");
    assert_eq!(ll.client_id, "antigravity");
    assert!(ll.supports_ignition);
}

#[test]
fn antigravity_stdio_rpc_serves_accounts_fingerprint_card_and_lamplighter_accounts() {
    let tmp = TempDir::new().unwrap();
    let swivox_dir = tmp.path().join("swivox");
    let data_dir = swivox_dir.join("plugins/data/antigravity");
    let plugin_dir = swivox_dir.join("plugins/installed/antigravity");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&plugin_dir).unwrap();
    unsafe {
        std::env::set_var("SWIVOX_STATE_DIR", &swivox_dir);
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async move {

    // 写入隔离状态目录下的 antigravity-accounts.json
    std::fs::write(
        swivox_dir.join("antigravity-accounts.json"),
        r#"{
            "activeAccountId": "ag-1",
            "accounts": [{
                "id": "ag-1",
                "email": "studio@deepmind.com",
                "label": "Agy Ultra",
                "token": {
                    "accessToken": "ya29.agy",
                    "refreshToken": "1//0g-agy",
                    "expiryTimestamp": 1999999999,
                    "oauthClientKey": "personal"
                },
                "quota": {
                    "subscriptionTier": "ULTRA",
                    "updatedAt": 1900000000,
                    "groups": [{
                        "groupId": "gemini",
                        "displayName": "Gemini",
                        "fiveHourPercentage": 88.0,
                        "fiveHourResetTime": 1900018000,
                        "weeklyPercentage": 95.0,
                        "weeklyResetTime": 1900600000
                    }]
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
        data_dir,
        swivox_dir,
    };
    let srv_task = tokio::spawn(async move {
        run_stdio_rpc_with_io(Arc::new(AntigravityStdioRpcHandler), ctx, srv_r, srv_w)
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

    let snap: StandardAccountsSnapshot = serde_json::from_value(
        rpc_call(&mut cli_w, &mut lines, 1, "accounts.snapshot", json!({})).await,
    )
    .unwrap();
    assert_eq!(snap.active_account_id.as_deref(), Some("ag-1"));
    assert_eq!(snap.accounts.len(), 1);
    assert_eq!(snap.accounts[0].email, "studio@deepmind.com");
    assert_eq!(snap.accounts[0].quota_groups.len(), 1);
    assert!(!snap.custom_cards.is_empty());

    let summary: PluginRuntimeSummary = serde_json::from_value(
        rpc_call(&mut cli_w, &mut lines, 2, "host.runtime_summary", json!({})).await,
    )
    .unwrap();
    assert_eq!(summary.account_or_profile_count, 1);

    let det: HostClientDetection = serde_json::from_value(
        rpc_call(&mut cli_w, &mut lines, 3, "host.detect", json!({})).await,
    )
    .unwrap();
    assert_eq!(det.targets.len(), 2);

    let ll_accs: Vec<PluginLamplighterAccount> = serde_json::from_value(
        rpc_call(&mut cli_w, &mut lines, 4, "lamplighter.accounts", json!({})).await,
    )
    .unwrap();
    assert_eq!(ll_accs.len(), 1);
    assert_eq!(ll_accs[0].client_id, "antigravity");

    let roots: Vec<PluginCacheRootSpec> = serde_json::from_value(
        rpc_call(&mut cli_w, &mut lines, 5, "host.cache_roots", json!({})).await,
    )
    .unwrap();
    assert!(!roots.is_empty());

    let _ = rpc_call(&mut cli_w, &mut lines, 6, "lifecycle.shutdown", json!({})).await;
    drop(cli_w);
    srv_task.await.unwrap();
    });
}
