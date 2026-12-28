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
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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

#[cfg(unix)]
fn build_mock_rpc_plugin_zip(id: &str, version: &str, min_host: &str, broken: bool) -> Vec<u8> {
    let manifest = format!(
        r#"{{
            "apiVersion": 1,
            "id": "{id}",
            "name": "Mock {id}",
            "vendor": "Swivox",
            "version": "{version}",
            "minHostVersion": "{min_host}",
            "releaseTag": "plugin-{id}-v{version}",
            "changelogZh": "版本 {version} 更新摘要",
            "changelogEn": "Version {version} changelog",
            "entrypoint": {{ "any": "bin/worker.sh" }},
            "supportedPlatforms": ["macOS", "Linux"],
            "uiMode": "standard"
        }}"#
    );
    let script = if broken {
        "#!/bin/sh\necho 'fatal startup crash' >&2\nexit 1\n".to_string()
    } else {
        r#"#!/bin/sh
while IFS= read -r line; do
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
      printf '{"jsonrpc":"2.0","id":%s,"result":{"found":true,"running":false}}\n' "$req_id"
      ;;
    *'"host.runtime_summary"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"accountOrProfileCount":0,"homeDir":"/tmp","running":false}}\n' "$req_id"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"result":null}\n' "$req_id"
      ;;
  esac
done
"#
        .to_string()
    };
    build_zip_bytes(&[
        ("plugin.json", manifest.as_bytes()),
        ("bin/worker.sh", script.as_bytes()),
    ])
}

#[cfg(unix)]
#[test]
fn upgrade_creates_rollback_slot_preserves_disabled_state_and_same_version_keeps_rollback() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_scope, state_dir) = ScopedStateDir::new();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");

    rt.block_on(async move {
        let zip_030 = build_mock_rpc_plugin_zip("mock-ver", "0.3.0", "0.2.0", false);
        let zip_031 = build_mock_rpc_plugin_zip("mock-ver", "0.3.1", "0.2.0", false);
        let zip_032 = build_mock_rpc_plugin_zip("mock-ver", "0.3.2", "0.2.0", false);

        install_plugin_from_zip_bytes(&zip_030, None, "official").expect("install 0.3.0");
        assert_eq!(
            swivox_core::plugin_installer::rollback_plugin_manifest("mock-ver"),
            None
        );

        // Upgrade 0.3.0 -> 0.3.1 creates rollback slot 0.3.0, cleanly closes the smoke-ping probe (no leaked dead-runtime entry in WORKER_POOL), and leaves live RPC healthy
        install_plugin_from_zip_bytes(&zip_031, None, "official").expect("upgrade 0.3.1");
        assert_eq!(
            running_plugin_worker_pid("mock-ver").await,
            None,
            "smoke_ping must stop its temporary probe worker instead of leaving a dead-runtime zombie in WORKER_POOL"
        );
        let det_after_upgrade: HostClientDetection = call_plugin_rpc(
            "mock-ver",
            "host.detect",
            serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .expect("RPC immediately after local upgrade must succeed without dead-runtime timeout");
        assert!(det_after_upgrade.found);
        assert_eq!(
            swivox_core::plugin_registry::installed_plugin_manifest("mock-ver")
                .unwrap()
                .version,
            "0.3.1"
        );
        assert_eq!(
            swivox_core::plugin_installer::rollback_plugin_manifest("mock-ver")
                .unwrap()
                .version,
            "0.3.0"
        );

        // Reinstalling identical version 0.3.1 must NOT clobber rollback 0.3.0
        install_plugin_from_zip_bytes(&zip_031, None, "official").expect("reinstall 0.3.1");
        assert_eq!(
            swivox_core::plugin_installer::rollback_plugin_manifest("mock-ver")
                .unwrap()
                .version,
            "0.3.0"
        );

        // Disable plugin and upgrade 0.3.1 -> 0.3.2: must stay Disabled and update rollback to 0.3.1
        set_plugin_enabled("mock-ver", false)
            .await
            .expect("disable 0.3.1");
        install_plugin_from_zip_bytes(&zip_032, None, "official")
            .expect("upgrade disabled to 0.3.2");
        assert_eq!(plugin_state("mock-ver"), PluginLifecycleState::Disabled);
        let item = inspect_plugin_catalog()
            .into_iter()
            .find(|i| i.id == "mock-ver")
            .expect("mock-ver catalog item");
        assert_eq!(item.version, "0.3.2");
        assert_eq!(item.rollback_version.as_deref(), Some("0.3.1"));

        // Manual rollback restores 0.3.1 and clears rollback slot
        let restored = swivox_core::plugin_installer::rollback_installed_plugin("mock-ver")
            .await
            .expect("manual rollback to 0.3.1");
        assert_eq!(restored.version, "0.3.1");
        assert_eq!(
            swivox_core::plugin_registry::installed_plugin_manifest("mock-ver")
                .unwrap()
                .version,
            "0.3.1"
        );
        assert!(!state_dir.join("plugins/rollback/mock-ver").exists());

        // Uninstall also ensures any rollback dir is cleaned
        install_plugin_from_zip_bytes(&zip_032, None, "official").unwrap();
        assert!(state_dir.join("plugins/rollback/mock-ver").exists());
        uninstall_plugin("mock-ver", true).await.unwrap();
        assert!(!state_dir.join("plugins/rollback/mock-ver").exists());
    });
}

#[cfg(unix)]
#[test]
fn broken_plugin_upgrade_failing_smoke_ping_auto_rolls_back_to_working_version() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_scope, _state_dir) = ScopedStateDir::new();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");

    rt.block_on(async move {
        let zip_030 = build_mock_rpc_plugin_zip("mock-smoke", "0.3.0", "0.2.0", false);
        let zip_031 = build_mock_rpc_plugin_zip("mock-smoke", "0.3.1", "0.2.0", false);
        let zip_032_broken = build_mock_rpc_plugin_zip("mock-smoke", "0.3.2", "0.2.0", true);

        install_plugin_from_zip_bytes(&zip_030, None, "official").unwrap();
        install_plugin_from_zip_bytes(&zip_031, None, "official").unwrap();
        assert!(is_plugin_enabled("mock-smoke"));

        // Upgrading 0.3.1 -> broken 0.3.2 must fail smoke ping and automatically restore 0.3.1!
        let err = install_plugin_from_zip_bytes(&zip_032_broken, None, "official")
            .expect_err("broken 0.3.2 must fail smoke check");
        let err_msg = format!("{err:#}");
        assert!(
            err_msg.contains("0.3.1"),
            "expected auto-rollback message referencing 0.3.1, got: {err_msg}"
        );
        assert_eq!(
            swivox_core::plugin_registry::installed_plugin_manifest("mock-smoke")
                .unwrap()
                .version,
            "0.3.1"
        );
        assert_eq!(plugin_state("mock-smoke"), PluginLifecycleState::Enabled);
        swivox_core::plugin_runner::stop_plugin_worker("mock-smoke").await;
    });
}

#[cfg(unix)]
#[test]
fn host_compatibility_falls_back_to_previous_releases_and_flags_blocked_upgrades() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_scope, state_dir) = ScopedStateDir::new();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");

    struct IndexEnvGuard(Option<std::ffi::OsString>);
    impl Drop for IndexEnvGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.0 {
                    Some(v) => std::env::set_var("SWIVOX_PLUGIN_INDEX_URL", v),
                    None => std::env::remove_var("SWIVOX_PLUGIN_INDEX_URL"),
                }
            }
        }
    }

    let remote_dir = state_dir.join("remote-feed");
    std::fs::create_dir_all(&remote_dir).unwrap();
    let zip_031 = build_mock_rpc_plugin_zip("mock-compat", "0.3.1", "0.2.0", false);
    let zip_040 = build_mock_rpc_plugin_zip("mock-compat", "0.4.0", "99.0.0", false);
    let sha_031 = format!("{:x}", Sha256::digest(&zip_031));
    let sha_040 = format!("{:x}", Sha256::digest(&zip_040));
    std::fs::write(
        remote_dir.join("swivox-plugin-mock-compat-v0.3.1-any.zip"),
        &zip_031,
    )
    .unwrap();
    std::fs::write(
        remote_dir.join("swivox-plugin-mock-compat-v0.4.0-any.zip"),
        &zip_040,
    )
    .unwrap();

    let index_path = remote_dir.join("index.json");
    std::fs::write(
        &index_path,
        format!(
            r#"{{
                "schemaVersion": 1,
                "repository": "aurorax-neo/swivox",
                "plugins": [
                    {{
                        "id": "mock-compat",
                        "name": "Mock Compat",
                        "vendor": "Swivox",
                        "version": "0.4.0",
                        "apiVersion": 1,
                        "official": true,
                        "minHostVersion": "99.0.0",
                        "releaseTag": "plugin-mock-compat-v0.4.0",
                        "changelogZh": "v0.4.0 需新版主体",
                        "packages": {{
                            "any": {{
                                "url": "swivox-plugin-mock-compat-v0.4.0-any.zip",
                                "sha256": "{sha_040}",
                                "sizeBytes": {}
                            }}
                        }},
                        "previousReleases": [
                            {{
                                "version": "0.3.5",
                                "apiVersion": 1,
                                "minHostVersion": "0.2.0",
                                "releaseTag": "plugin-mock-compat-v0.3.5",
                                "packages": {{}}
                            }},
                            {{
                                "version": "0.3.1",
                                "apiVersion": 1,
                                "minHostVersion": "0.2.0",
                                "releaseTag": "plugin-mock-compat-v0.3.1",
                                "changelogZh": "v0.3.1 兼容当前主体",
                                "packages": {{
                                    "any": {{
                                        "url": "swivox-plugin-mock-compat-v0.3.1-any.zip",
                                        "sha256": "{sha_031}",
                                        "sizeBytes": {}
                                    }}
                                }}
                            }}
                        ]
                    }}
                ]
            }}"#,
            zip_040.len(),
            zip_031.len()
        ),
    )
    .unwrap();

    let prev_idx = std::env::var_os("SWIVOX_PLUGIN_INDEX_URL");
    unsafe {
        std::env::set_var("SWIVOX_PLUGIN_INDEX_URL", &index_path);
    }
    let _idx_guard = IndexEnvGuard(prev_idx);

    rt.block_on(async move {
        swivox_core::plugin_installer::refresh_remote_plugin_catalog(true)
            .await
            .expect("refresh local index");

        // 1. Before installation: catalog identifies blocked latest 0.4.0 + compatible fallback 0.3.1
        let item_before = inspect_plugin_catalog()
            .into_iter()
            .find(|i| i.id == "mock-compat")
            .expect("mock-compat in catalog");
        assert_eq!(item_before.blocked_latest_version.as_deref(), Some("0.4.0"));
        assert_eq!(
            item_before.compatible_install_version.as_deref(),
            Some("0.3.1")
        );
        assert!(item_before.download_available);

        // 2. Installing from catalog automatically installs compatible historical fallback 0.3.1!
        let installed =
            swivox_core::plugin_installer::install_plugin_from_catalog("mock-compat", None)
                .await
                .expect("install compatible fallback 0.3.1");
        assert_eq!(installed.version, "0.3.1");

        // 3. Once 0.3.1 is installed: update_available is None, blocked_latest_version is Some("0.4.0"),
        //    and host_compatibility reports RequiresHostUpgrade(99.0.0)
        let item_after = inspect_plugin_catalog()
            .into_iter()
            .find(|i| i.id == "mock-compat")
            .expect("mock-compat after install");
        assert_eq!(item_after.version, "0.3.1");
        assert_eq!(item_after.update_available, None);
        assert_eq!(item_after.blocked_latest_version.as_deref(), Some("0.4.0"));
        assert_eq!(
            item_after.host_compatibility,
            swivox_plugin_api::PluginHostCompatibility::RequiresHostUpgrade {
                required_min: "99.0.0".to_string(),
                current_host: env!("CARGO_PKG_VERSION").to_string(),
            }
        );
        swivox_core::plugin_runner::stop_plugin_worker("mock-compat").await;
    });
}

#[test]
fn enforces_https_on_remote_plugin_urls_tightens_private_exports_and_detects_relay_legacy_data() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_scope, state_dir) = ScopedStateDir::new();

    // 1. Remote plaintext http:// must be rejected; https:// and loopback http:// allowed
    assert!(
        swivox_core::plugin_installer::validate_remote_http_url_security(
            "http://evil.example.com/plugins/index.json"
        )
        .is_err(),
        "remote plaintext http:// must be blocked"
    );
    assert!(
        swivox_core::plugin_installer::upsert_plugin_source(
            "Insecure Feed",
            "http://evil.example.com/index.json"
        )
        .is_err()
    );
    assert!(
        swivox_core::plugin_installer::validate_remote_http_url_security(
            "https://github.com/aurorax-neo/swivox/releases/download/plugins-catalog/plugins-index.json"
        )
        .is_ok()
    );
    assert!(
        swivox_core::plugin_installer::validate_remote_http_url_security(
            "http://127.0.0.1:18080/test-plugin.zip"
        )
        .is_ok()
    );

    // 2. Relay-only v0.2.5 upgraders (no official-accounts.json) still get Codex recovery badge
    assert!(!swivox_core::plugin_registry::has_legacy_or_saved_plugin_data("codex"));
    std::fs::write(
        state_dir.join("settings.json"),
        br#"{"relay_profiles":[{"id":"r1","name":"Custom Relay"}]}"#,
    )
    .unwrap();
    assert!(swivox_core::plugin_registry::has_legacy_or_saved_plugin_data("codex"));

    // 3. atomic_write_private forces 0600 even when overwriting an existing 0644 export target outside ~/.swivox
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let ext_dir = TempDir::new().unwrap();
        let export_file = ext_dir.path().join("exported-accounts.json");
        std::fs::write(&export_file, b"old-public").unwrap();
        std::fs::set_permissions(&export_file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            std::fs::metadata(&export_file).unwrap().permissions().mode() & 0o777,
            0o644
        );

        swivox_core::settings::atomic_write_private(&export_file, b"{\"secret\":\"1//0g\"}")
            .expect("atomic_write_private");
        assert_eq!(
            std::fs::metadata(&export_file).unwrap().permissions().mode() & 0o777,
            0o600,
            "atomic_write_private must tighten pre-existing 0644 file to 0600"
        );
    }
}

#[cfg(unix)]
#[test]
fn cold_catalog_includes_cross_platform_gemini_and_install_refreshes_stale_cache() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_scope, state_dir) = ScopedStateDir::new();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime");

    struct IndexEnvGuard(Option<std::ffi::OsString>);
    impl Drop for IndexEnvGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.0 {
                    Some(v) => std::env::set_var("SWIVOX_PLUGIN_INDEX_URL", v),
                    None => std::env::remove_var("SWIVOX_PLUGIN_INDEX_URL"),
                }
            }
        }
    }

    // 1. 全新冷启动（无 catalog-cache.json、无历史数据）也必须立即展示包括 Gemini 在内的官方插件占位卡片，且 Gemini 声明全平台支持
    let prev_idx = std::env::var_os("SWIVOX_PLUGIN_INDEX_URL");
    let missing_idx = state_dir.join("not-yet-created-index.json");
    unsafe {
        std::env::set_var("SWIVOX_PLUGIN_INDEX_URL", &missing_idx);
    }
    let _idx_guard = IndexEnvGuard(prev_idx);

    let cold_catalog = inspect_plugin_catalog();
    let cold_gemini = cold_catalog
        .iter()
        .find(|i| i.id == "gemini")
        .expect("cold catalog must expose Gemini placeholder card");
    assert_eq!(cold_gemini.state, PluginLifecycleState::NotInstalled);
    assert!(
        cold_gemini.supported_platforms.iter().any(|p| p == "Windows")
            && cold_gemini.supported_platforms.iter().any(|p| p == "Linux")
            && cold_gemini.supported_platforms.iter().any(|p| p == "macOS"),
        "cold Gemini placeholder must declare macOS/Windows/Linux, got {:?}",
        cold_gemini.supported_platforms
    );

    // 2. 写入一份陈旧的 catalog-cache.json（updatedAt 很久以前，且 gemini 缺少当前平台包）
    std::fs::create_dir_all(state_dir.join("plugins")).unwrap();
    std::fs::write(
        state_dir.join("plugins/catalog-cache.json"),
        r#"{
            "updatedAt": 100,
            "entries": [
                {
                    "sourceId": "official",
                    "sourceName": "Swivox Official",
                    "officialSource": true,
                    "entry": {
                        "id": "gemini",
                        "name": "Gemini",
                        "vendor": "Google",
                        "version": "0.3.0",
                        "apiVersion": 1,
                        "official": true,
                        "minHostVersion": "0.3.0",
                        "packages": {
                            "unsupported-arch": { "url": "https://example.com/old.zip" }
                        }
                    }
                }
            ]
        }"#,
    )
    .unwrap();

    rt.block_on(async move {
        // 3. force_network=true 且源不可达时必须返回 Err，绝不静默返回陈旧缓存误导用户
        assert!(
            swivox_core::plugin_installer::refresh_remote_plugin_catalog(true)
                .await
                .is_err(),
            "forced refresh must report real error instead of returning stale cache"
        );

        // 4. 线上索引就绪后，非强制刷新（TTL 过期）与 install_plugin_from_catalog 都应自动拉取最新 gemini 0.3.11 并安装成功
        let feed_dir = state_dir.join("fresh-feed");
        std::fs::create_dir_all(&feed_dir).unwrap();
        let gem_zip = build_mock_rpc_plugin_zip("gemini", "0.3.11", "0.3.0", false);
        let gem_sha = format!("{:x}", Sha256::digest(&gem_zip));
        std::fs::write(feed_dir.join("gemini-0.3.11.zip"), &gem_zip).unwrap();
        let fresh_idx = feed_dir.join("index.json");
        std::fs::write(
            &fresh_idx,
            format!(
                r#"{{
                    "schemaVersion": 1,
                    "repository": "aurorax-neo/swivox",
                    "plugins": [
                        {{
                            "id": "gemini",
                            "name": "Gemini",
                            "vendor": "Google",
                            "version": "0.3.11",
                            "apiVersion": 1,
                            "official": true,
                            "minHostVersion": "0.3.0",
                            "supportedPlatforms": ["macOS", "Windows", "Linux"],
                            "packages": {{
                                "any": {{
                                    "url": "gemini-0.3.11.zip",
                                    "sha256": "{gem_sha}",
                                    "sizeBytes": {}
                                }}
                            }}
                        }}
                    ]
                }}"#,
                gem_zip.len()
            ),
        )
        .unwrap();
        unsafe {
            std::env::set_var("SWIVOX_PLUGIN_INDEX_URL", &fresh_idx);
        }

        let installed =
            swivox_core::plugin_installer::install_plugin_from_catalog("gemini", None)
                .await
                .expect("install_plugin_from_catalog must refresh stale cache and install 0.3.11");
        assert_eq!(installed.id, "gemini");
        assert_eq!(installed.version, "0.3.11");
        swivox_core::plugin_runner::stop_plugin_worker("gemini").await;
    });
}
