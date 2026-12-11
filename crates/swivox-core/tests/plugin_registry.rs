use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use swivox_core::lamplighter::config::active_isolated_client_ids;
use swivox_core::plugin_registry::{
    collect_enabled_external_lamplighter_accounts, enabled_plugin_ids,
    ensure_plugin_registry_persisted, has_persisted_plugin_registry, inspect_plugin_catalog,
    install_plugin, is_plugin_enabled, is_plugin_installed, load_plugin_registry, plugin_state,
    register_provider_plugin, set_plugin_enabled, uninstall_plugin,
};
use swivox_plugin_api::{
    HostClientDetection, PluginDescriptor, PluginLamplighterAccount, PluginLifecycleState,
    PluginRuntimeSummary, ProviderPlugin,
};
use tempfile::TempDir;

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct MockProviderPlugin {
    desc: PluginDescriptor,
    data_filename: &'static str,
}

#[async_trait]
impl ProviderPlugin for MockProviderPlugin {
    fn descriptor(&self) -> PluginDescriptor {
        self.desc.clone()
    }

    fn detect_host_installation(&self) -> HostClientDetection {
        HostClientDetection {
            found: true,
            running: false,
            version: Some("1.0.0".to_string()),
            path: Some("/Applications/Mock.app".to_string()),
            extra_badge: Some("Code Mode".to_string()),
        }
    }

    fn runtime_summary(&self) -> PluginRuntimeSummary {
        PluginRuntimeSummary {
            account_or_profile_count: 1,
            active_label: Some("user@example.com".to_string()),
            home_dir: "/tmp/mock".to_string(),
            running: false,
        }
    }

    fn on_install(&self, plugin_workspace_dir: &Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(plugin_workspace_dir)?;
        let data_file = plugin_workspace_dir.join(self.data_filename);
        if !data_file.exists() {
            std::fs::write(&data_file, br#"{"accounts":[{"id":"acc-1"}]}"#)?;
        }
        Ok(())
    }

    fn on_uninstall(
        &self,
        plugin_workspace_dir: &Path,
        purge_user_data: bool,
    ) -> anyhow::Result<()> {
        if purge_user_data {
            let data_file = plugin_workspace_dir.join(self.data_filename);
            if data_file.is_file() {
                std::fs::remove_file(data_file)?;
            }
        }
        Ok(())
    }

    fn collect_lamplighter_accounts(&self) -> Vec<PluginLamplighterAccount> {
        if self.desc.id == "gemini" {
            vec![PluginLamplighterAccount {
                client_id: "gemini".to_string(),
                account_key: "swivox_gemini:gem-1".to_string(),
                provider: "gemini".to_string(),
                email: "gem@example.com".to_string(),
                note_name: None,
                source_kind: "swivox_gemini",
                raw_account_id: "gem-1".to_string(),
                access_token: "ya29.mock".to_string(),
                refresh_token: Some("1//mock".to_string()),
                chatgpt_account_id: None,
                google_project_id: Some("proj-1".to_string()),
                proxy_spec: None,
                cached_plan: Some("PRO".to_string()),
            }]
        } else {
            Vec::new()
        }
    }
}

fn register_mock_builtin_plugins() {
    for (id, name, filename) in [
        ("codex", "OpenAI Codex", "codex-data.json"),
        ("antigravity", "Google Antigravity", "ag-data.json"),
        ("gemini", "Google Gemini.app", "accounts.json"),
    ] {
        register_provider_plugin(Arc::new(MockProviderPlugin {
            desc: PluginDescriptor {
                id,
                name,
                vendor: "Test",
                version: "0.2.6",
                summary_zh: "测试服务商插件",
                summary_en: "Test provider plugin",
                capabilities_zh: &["OAuth"],
                capabilities_en: &["OAuth"],
                supported_platforms: &["macOS"],
                proxy_slots: &[],
                lamplighter_client_id: Some(id),
            },
            data_filename: filename,
        }));
    }
}

struct ScopedStateDir {
    _temp: TempDir,
    prev: Option<std::ffi::OsString>,
}

impl ScopedStateDir {
    fn new() -> (Self, std::path::PathBuf) {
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

#[test]
fn fresh_install_starts_as_pure_host_shell_with_zero_installed_plugins() {
    let _guard = ENV_LOCK.lock().unwrap();
    register_mock_builtin_plugins();
    let (_scope, state_dir) = ScopedStateDir::new();

    assert!(!has_persisted_plugin_registry());
    let inferred = load_plugin_registry();
    assert_eq!(
        inferred.plugins.get("codex").map(|r| r.state),
        Some(PluginLifecycleState::NotInstalled)
    );
    assert_eq!(
        inferred.plugins.get("antigravity").map(|r| r.state),
        Some(PluginLifecycleState::NotInstalled)
    );
    assert_eq!(
        inferred.plugins.get("gemini").map(|r| r.state),
        Some(PluginLifecycleState::NotInstalled)
    );
    assert!(enabled_plugin_ids().is_empty());
    assert!(active_isolated_client_ids().is_empty());

    // 首次启动落盘 registry.json 后，即便宿主壳子随后写入全局 settings.json，也不得把 codex 误判为已安装。
    ensure_plugin_registry_persisted().expect("persist initial registry");
    assert!(has_persisted_plugin_registry());
    std::fs::write(state_dir.join("settings.json"), br#"{"active_tool":"codex"}"#)
        .expect("write global settings.json");

    assert_eq!(plugin_state("codex"), PluginLifecycleState::NotInstalled);
    assert!(!is_plugin_installed("codex"));
    assert!(!is_plugin_enabled("codex"));
}

#[test]
fn legacy_upgrade_automatically_enables_existing_providers_only() {
    let _guard = ENV_LOCK.lock().unwrap();
    register_mock_builtin_plugins();
    let (_scope, state_dir) = ScopedStateDir::new();

    std::fs::write(
        state_dir.join("official-accounts.json"),
        br#"{"accounts":[{"id":"oa-1","email":"dev@openai.com"}]}"#,
    )
    .unwrap();
    std::fs::write(
        state_dir.join("antigravity-accounts.json"),
        br#"{"accounts":[{"id":"ag-1","email":"dev@google.com"}]}"#,
    )
    .unwrap();

    let persisted = ensure_plugin_registry_persisted().expect("persist migrated registry");
    assert_eq!(
        persisted.plugins["codex"].state,
        PluginLifecycleState::Enabled
    );
    assert_eq!(
        persisted.plugins["antigravity"].state,
        PluginLifecycleState::Enabled
    );
    assert_eq!(
        persisted.plugins["gemini"].state,
        PluginLifecycleState::NotInstalled
    );
    assert_eq!(enabled_plugin_ids(), vec!["codex", "antigravity"]);
    assert_eq!(active_isolated_client_ids(), vec!["codex", "antigravity"]);
    assert!(
        state_dir
            .join("plugins")
            .join("codex")
            .join("manifest.json")
            .is_file()
    );
    assert!(
        state_dir
            .join("plugins")
            .join("antigravity")
            .join("manifest.json")
            .is_file()
    );
    assert!(
        !state_dir
            .join("plugins")
            .join("gemini")
            .join("manifest.json")
            .exists()
    );
}

#[test]
fn plugin_lifecycle_install_toggle_and_uninstall_gates_lamplighter_and_purge() {
    let _guard = ENV_LOCK.lock().unwrap();
    register_mock_builtin_plugins();
    let (_scope, state_dir) = ScopedStateDir::new();
    ensure_plugin_registry_persisted().unwrap();

    // 1. 安装 Gemini.app 插件 -> 立即变为 Enabled，生成 manifest.json 并被点灯人纳管
    install_plugin("gemini", None).expect("install gemini plugin");
    assert!(is_plugin_installed("gemini"));
    assert!(is_plugin_enabled("gemini"));
    assert_eq!(active_isolated_client_ids(), vec!["gemini"]);
    assert_eq!(collect_enabled_external_lamplighter_accounts().len(), 1);

    let gemini_dir = state_dir.join("plugins").join("gemini");
    assert!(gemini_dir.join("manifest.json").is_file());
    assert!(gemini_dir.join("accounts.json").is_file());

    // 2. 停用 Gemini.app 插件 -> 仍已安装但不再参与启用列表与点灯人采集
    set_plugin_enabled("gemini", false, None).expect("disable gemini plugin");
    assert_eq!(plugin_state("gemini"), PluginLifecycleState::Disabled);
    assert!(is_plugin_installed("gemini"));
    assert!(!is_plugin_enabled("gemini"));
    assert!(active_isolated_client_ids().is_empty());
    assert!(collect_enabled_external_lamplighter_accounts().is_empty());

    // 3. 重新开启 Gemini.app 插件
    set_plugin_enabled("gemini", true, None).expect("re-enable gemini plugin");
    assert!(is_plugin_enabled("gemini"));
    assert_eq!(active_isolated_client_ids(), vec!["gemini"]);

    // 4. 卸载但不清理数据 (purge_user_data = false) -> manifest 移除，accounts.json 保留
    uninstall_plugin("gemini", false).expect("uninstall without purge");
    assert_eq!(plugin_state("gemini"), PluginLifecycleState::NotInstalled);
    assert!(!gemini_dir.join("manifest.json").exists());
    assert!(gemini_dir.join("accounts.json").is_file());
    assert!(active_isolated_client_ids().is_empty());

    // 5. 再次安装并执行彻底清理卸载 (purge_user_data = true) -> accounts.json 被安全清理
    install_plugin("gemini", None).expect("reinstall gemini");
    uninstall_plugin("gemini", true).expect("uninstall with purge");
    assert_eq!(plugin_state("gemini"), PluginLifecycleState::NotInstalled);
    assert!(!gemini_dir.join("accounts.json").exists());

    let catalog = inspect_plugin_catalog();
    assert_eq!(catalog.len(), 3);
}
