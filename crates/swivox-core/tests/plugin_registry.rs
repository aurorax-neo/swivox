use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use sha2::{Digest, Sha256};
use swivox_core::lamplighter;
use swivox_core::lamplighter::config::active_isolated_client_ids;
use swivox_core::plugin_installer::{
    install_plugin_from_local_path, install_plugin_from_zip_bytes,
};
use swivox_core::plugin_registry::{
    enabled_plugin_ids, ensure_plugin_registry_persisted, has_persisted_plugin_registry,
    inspect_plugin_catalog, is_plugin_enabled, is_plugin_installed, plugin_state,
    set_plugin_enabled, uninstall_plugin,
};
use swivox_core::plugin_runner::{
    call_plugin_rpc, running_plugin_worker_pid, sync_enabled_plugins_lamplighter_accounts,
};
use swivox_plugin_api::{HostClientDetection, PluginLifecycleState};
use tempfile::TempDir;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct ScopedStateDir {
    _temp: TempDir,
    prev: Option<std::ffi::OsString>,
}

impl ScopedStateDir {
    fn new() -> (Self, PathBuf) {
        let temp = TempDir::new().expect("create temp state dir");
        let path = temp.path().to_path_buf();
        let prev = std::env::var_os("SWIVOX_STATE_DIR");
        // SAFETY: serialized via ENV_LOCK within this integration test binary.
        unsafe {
            std::env::set_var("SWIVOX_STATE_DIR", &path);
        }
        (Self { _temp: temp, prev }, path)
    }
}

impl Drop for ScopedStateDir {
    fn drop(&mut self) {
        // SAFETY: serialized via ENV_LOCK within this integration test binary.
        unsafe {
            match &self.prev {
                Some(v) => std::env::set_var("SWIVOX_STATE_DIR", v),
                None => std::env::remove_var("SWIVOX_STATE_DIR"),
            }
        }
    }
}

fn build_zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let cursor = std::io::Cursor::new(Vec::new());
    let mut zw = zip::ZipWriter::new(cursor);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o755);
    for (name, data) in entries {
        zw.start_file(*name, opts).unwrap();
        zw.write_all(data).unwrap();
    }
    zw.finish().unwrap().into_inner()
}

#[test]
fn fresh_install_starts_as_pure_host_shell_with_zero_installed_plugins() {
    let _guard = ENV_LOCK.lock().unwrap();
    let (_scope, state_dir) = ScopedStateDir::new();

    assert!(!has_persisted_plugin_registry());
    assert!(enabled_plugin_ids().is_empty());
    assert!(active_isolated_client_ids().is_empty());

    ensure_plugin_registry_persisted().expect("persist initial registry");
    assert!(has_persisted_plugin_registry());
    std::fs::write(state_dir.join("settings.json"), br#"{"active_tool":"codex"}"#).unwrap();

    assert_eq!(plugin_state("codex"), PluginLifecycleState::NotInstalled);
    assert!(!is_plugin_installed("codex"));
    assert!(!is_plugin_enabled("codex"));
}

#[test]
fn rejects_zip_with_path_traversal_or_sha256_mismatch_or_invalid_manifest() {
    let _guard = ENV_LOCK.lock().unwrap();
    let (_scope, state_dir) = ScopedStateDir::new();

    let valid_manifest = br#"{
        "apiVersion": 1,
        "id": "demo-safe",
        "name": "Demo Safe",
        "vendor": "Test",
        "version": "0.1.0",
        "entrypoint": { "any": "bin/run.sh" }
    }"#;

    // 1. Path traversal `../evil.sh` must be rejected
    let traversal_zip = build_zip_bytes(&[
        ("plugin.json", valid_manifest),
        ("../evil.sh", b"#!/bin/sh\n"),
    ]);
    assert!(
        install_plugin_from_zip_bytes(&traversal_zip, None, "local").is_err(),
        "must reject parent-dir path traversal"
    );
    assert!(!state_dir.join("plugins/installed/demo-safe").exists());

    // 2. SHA-256 mismatch must be rejected
    let clean_zip = build_zip_bytes(&[
        ("plugin.json", valid_manifest),
        ("bin/run.sh", b"#!/bin/sh\nexit 0\n"),
    ]);
    assert!(
        install_plugin_from_zip_bytes(
            &clean_zip,
            Some("0000000000000000000000000000000000000000000000000000000000000000"),
            "remote",
        )
        .is_err(),
        "must reject sha256 mismatch"
    );
    assert!(!state_dir.join("plugins/installed/demo-safe").exists());

    // 3. Unsupported apiVersion must be rejected
    let future_manifest = br#"{
        "apiVersion": 99,
        "id": "demo-future",
        "name": "Future",
        "vendor": "Test",
        "version": "1.0.0",
        "entrypoint": { "any": "bin/run.sh" }
    }"#;
    let bad_api_zip = build_zip_bytes(&[
        ("plugin.json", future_manifest),
        ("bin/run.sh", b"#!/bin/sh\n"),
    ]);
    assert!(install_plugin_from_zip_bytes(&bad_api_zip, None, "local").is_err());

    // 3b. minHostVersion > current host version must be rejected before touching installed/
    let newer_host_manifest = br#"{
        "apiVersion": 1,
        "id": "demo-newer-host",
        "name": "NewerHost",
        "vendor": "Test",
        "version": "1.0.0",
        "minHostVersion": "99.0.0",
        "entrypoint": { "any": "bin/run.sh" }
    }"#;
    let newer_host_zip = build_zip_bytes(&[
        ("plugin.json", newer_host_manifest),
        ("bin/run.sh", b"#!/bin/sh\n"),
    ]);
    assert!(install_plugin_from_zip_bytes(&newer_host_zip, None, "local").is_err());
    assert!(!state_dir.join("plugins/installed/demo-newer-host").exists());

    // 4. Exact SHA-256 match succeeds (and non-official source is never marked official)
    let real_sha = format!("{:x}", Sha256::digest(&clean_zip));
    let installed =
        install_plugin_from_zip_bytes(&clean_zip, Some(&real_sha), "remote").expect("valid zip");
    assert_eq!(installed.id, "demo-safe");
    assert!(is_plugin_installed("demo-safe"));
    let cat_item = inspect_plugin_catalog()
        .into_iter()
        .find(|i| i.id == "demo-safe")
        .expect("demo-safe in catalog");
    assert!(!cat_item.official, "non-official install source must not be marked official");
}

#[test]
fn legacy_enabled_registry_without_installed_package_degrades_to_not_installed_with_legacy_data_flag() {
    let _guard = ENV_LOCK.lock().unwrap();
    let (_scope, state_dir) = ScopedStateDir::new();

    // 模拟从 v0.2.5 升级：已有账号数据 + registry.json 曾记录 Enabled，但尚未下载 installed/<id>/plugin.json
    std::fs::create_dir_all(state_dir.join("plugins/gemini")).unwrap();
    std::fs::write(
        state_dir.join("plugins/gemini/accounts.json"),
        br#"{"accounts":[{"id":"g1","email":"legacy@google.com"}]}"#,
    )
    .unwrap();
    std::fs::write(
        state_dir.join("plugins/registry.json"),
        br#"{"schemaVersion":1,"plugins":{"gemini":{"state":"enabled","installedAt":100,"updatedAt":100}}}"#,
    )
    .unwrap();

    // 未下载插件包前不得视为已安装或已启用，避免启动不存在的子进程崩溃
    assert_eq!(plugin_state("gemini"), PluginLifecycleState::NotInstalled);
    assert!(!is_plugin_installed("gemini"));
    assert!(!is_plugin_enabled("gemini"));
    assert!(enabled_plugin_ids().is_empty());

    let catalog = inspect_plugin_catalog();
    let gem = catalog
        .iter()
        .find(|item| item.id == "gemini")
        .expect("gemini seed catalog entry");
    assert_eq!(gem.state, PluginLifecycleState::NotInstalled);
    assert!(gem.has_legacy_data);
}

#[cfg(unix)]
#[test]
fn installs_third_party_stdio_plugin_from_zip_handles_stderr_noise_crash_recovery_lamplighter_and_clean_uninstall() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_scope, state_dir) = ScopedStateDir::new();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");
    rt.block_on(async move {
    let manifest = r#"{
        "apiVersion": 1,
        "id": "demo-3p",
        "name": "Demo 3P Agent",
        "vendor": "Community",
        "version": "1.2.0",
        "entrypoint": { "any": "bin/worker.sh" },
        "summaryZh": "第三方测试插件",
        "summaryEn": "Third-party test plugin",
        "capabilitiesZh": ["独立配额"],
        "capabilitiesEn": ["Quota"],
        "supportedPlatforms": ["macOS", "Linux"],
        "uiMode": "standard",
        "features": {
            "lamplighter": {
                "clientId": "demo-3p",
                "supportsIgnition": false,
                "quotaGroups": []
            }
        }
    }"#.as_bytes();

    let script = r#"#!/bin/sh
DATA_DIR=""
while [ $# -gt 0 ]; do
  case "$1" in
    --data-dir) DATA_DIR="$2"; shift 2 ;;
    *) shift ;;
  esac
done
mkdir -p "$DATA_DIR"
echo "persisted-user-secret" > "$DATA_DIR/user-account.txt"
echo "[demo-3p] worker booted pid=$$" >&2

while IFS= read -r line; do
  echo "[demo-3p] noisy stderr for line" >&2
  req_id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -z "$req_id" ] && req_id=1
  case "$line" in
    *'"plugin.ping"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"pong":true,"apiVersion":1}}\n' "$req_id"
      ;;
    *'"lifecycle.shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"shutdown":true}}\n' "$req_id"
      exit 0
      ;;
    *'"host.detect"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"found":true,"running":false,"version":"3.4.0","path":"/Applications/Demo3P.app"}}\n' "$req_id"
      ;;
    *'"lamplighter.accounts"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":[{"clientId":"demo-3p","accountKey":"demo_3p:acc1","provider":"demo-3p","email":"3p@example.com","sourceKind":"plugin:demo-3p","rawAccountId":"acc1","accessToken":"tok_3p","cachedPlan":"Pro"}]}\n' "$req_id"
      ;;
    *'"lamplighter.refresh_token"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":"tok_3p_fresh"}\n' "$req_id"
      ;;
    *'"lamplighter.fetch_quota"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":[{"rawGroupKey":"demo-3p:main","sourceLabel":"Demo3P","detectedPlan":"Pro","fetchedAt":1900000000,"windows":[{"id":"five-hour","shortLabel":"5h","displayLabel":"5 小时","isFiveHour":true,"remainingPercent":82.0,"resetAt":1900018000},{"id":"seven-day","shortLabel":"7d","displayLabel":"7 天","isFiveHour":false,"remainingPercent":64.0,"resetAt":1900600000}]}]}\n' "$req_id"
      ;;
    *'"lifecycle.purge_data"'*)
      rm -f "$DATA_DIR/user-account.txt"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"purged":true}}\n' "$req_id"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"not found"}}\n' "$req_id"
      ;;
  esac
done
"#.as_bytes();

    let zip_bytes = build_zip_bytes(&[("plugin.json", manifest), ("bin/worker.sh", script)]);
    let zip_path = state_dir.join("demo-3p.zip");
    std::fs::write(&zip_path, &zip_bytes).unwrap();

    // 1. 安装第三方本地 .zip 插件包并自动启用
    let installed = install_plugin_from_local_path(&zip_path).expect("install 3p zip");
    assert_eq!(installed.id, "demo-3p");
    assert!(is_plugin_enabled("demo-3p"));
    assert_eq!(active_isolated_client_ids(), vec!["demo-3p".to_string()]);

    // 2. RPC 调用不受 stderr 日志干扰
    let detect: HostClientDetection =
        call_plugin_rpc("demo-3p", "host.detect", serde_json::json!({}), Duration::from_secs(5))
            .await
            .expect("host.detect over stdio");
    assert!(detect.found);
    assert_eq!(detect.version.as_deref(), Some("3.4.0"));

    let first_pid = running_plugin_worker_pid("demo-3p")
        .await
        .expect("worker running");

    // 3. 模拟子进程意外崩溃，下一次 RPC 调用须自动透明拉起新进程
    let _ = std::process::Command::new("kill")
        .args(["-9", &first_pid.to_string()])
        .status();
    tokio::time::sleep(Duration::from_millis(80)).await;

    let detect_after_crash: HostClientDetection =
        call_plugin_rpc("demo-3p", "host.detect", serde_json::json!({}), Duration::from_secs(5))
            .await
            .expect("auto respawn after crash");
    assert!(detect_after_crash.found);
    let second_pid = running_plugin_worker_pid("demo-3p")
        .await
        .expect("respawned worker pid");
    assert_ne!(first_pid, second_pid);

    // 4. 点灯人（Lamplighter）动态识别第三方插件客户端并通过 RPC 拉取 5h/7d 额度
    sync_enabled_plugins_lamplighter_accounts().await;
    let snap = lamplighter::refresh_client_now(Some("demo-3p"))
        .await
        .expect("lamplighter refresh 3p client");
    assert_eq!(snap.groups.len(), 1);
    assert_eq!(snap.groups[0].client_id, "demo-3p");
    assert_eq!(snap.groups[0].account_email, "3p@example.com");
    assert_eq!(snap.groups[0].windows.len(), 2);
    assert!((snap.groups[0].windows[0].remaining_percent - 82.0).abs() < 1e-4);

    // 5. 关闭插件时子进程立即退出
    set_plugin_enabled("demo-3p", false).await.expect("disable 3p");
    assert!(running_plugin_worker_pid("demo-3p").await.is_none());
    assert!(active_isolated_client_ids().is_empty());

    // 6. 默认卸载（purge_user_data = false）：删除 installed/demo-3p，保留 data/demo-3p/user-account.txt
    let data_file = state_dir.join("plugins/data/demo-3p/user-account.txt");
    assert!(data_file.is_file());
    uninstall_plugin("demo-3p", false).await.expect("uninstall keep data");
    assert!(!state_dir.join("plugins/installed/demo-3p").exists());
    assert!(data_file.is_file());

    // 7. 重新安装并勾选彻底清理（purge_user_data = true）：installed 与 data 下的插件文件一并清理
    install_plugin_from_local_path(&zip_path).expect("reinstall 3p");
    let _: HostClientDetection =
        call_plugin_rpc("demo-3p", "host.detect", serde_json::json!({}), Duration::from_secs(5))
            .await
            .unwrap();
    uninstall_plugin("demo-3p", true).await.expect("uninstall purge data");
    assert!(!state_dir.join("plugins/installed/demo-3p").exists());
    assert!(!data_file.exists());
    });
}
