use std::sync::Arc;

use serde_json::{Value, json};
use swivox_plugin_api::{
    HostClientDetection, JsonRpcResponse, PluginCacheRootSpec, PluginPackageManifest,
    PluginRuntimeContext, PluginRuntimeSummary, PluginUiMode, run_stdio_rpc_with_io,
};
use swivox_plugin_codex::CodexStdioRpcHandler;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[test]
fn codex_plugin_json_manifest_is_valid_and_declares_codex_native_ui_mode() {
    let raw = include_str!("../plugin.json");
    let manifest: PluginPackageManifest =
        serde_json::from_str(raw).expect("parse codex plugin.json");
    manifest.validate().expect("validate codex plugin.json");
    assert_eq!(manifest.id, "codex");
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest.version, "0.3.0");
    assert_eq!(manifest.ui_mode, PluginUiMode::CodexNative);
    let ll = manifest.features.lamplighter.expect("codex lamplighter");
    assert_eq!(ll.client_id, "codex");
    assert!(ll.supports_ignition);
}

#[tokio::test]
async fn codex_stdio_rpc_serves_host_detect_runtime_summary_and_cache_roots() {
    let tmp = TempDir::new().unwrap();
    let swivox_dir = tmp.path().join("swivox");
    let data_dir = swivox_dir.join("plugins/data/codex");
    let plugin_dir = swivox_dir.join("plugins/installed/codex");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&plugin_dir).unwrap();

    let (client_io, server_io) = tokio::io::duplex(65536);
    let (srv_r, srv_w) = tokio::io::split(server_io);
    let (cli_r, mut cli_w) = tokio::io::split(client_io);

    let ctx = PluginRuntimeContext {
        plugin_dir,
        data_dir,
        swivox_dir,
    };
    let srv_task = tokio::spawn(async move {
        run_stdio_rpc_with_io(Arc::new(CodexStdioRpcHandler), ctx, srv_r, srv_w)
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

    let _det: HostClientDetection = serde_json::from_value(
        rpc_call(&mut cli_w, &mut lines, 1, "host.detect", json!({})).await,
    )
    .unwrap();
    let _sum: PluginRuntimeSummary = serde_json::from_value(
        rpc_call(&mut cli_w, &mut lines, 2, "host.runtime_summary", json!({})).await,
    )
    .unwrap();
    let roots: Vec<PluginCacheRootSpec> = serde_json::from_value(
        rpc_call(&mut cli_w, &mut lines, 3, "host.cache_roots", json!({})).await,
    )
    .unwrap();
    assert!(!roots.is_empty());

    let _ = rpc_call(&mut cli_w, &mut lines, 4, "lifecycle.shutdown", json!({})).await;
    drop(cli_w);
    srv_task.await.unwrap();
}
