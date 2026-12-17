use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use swivox_backend::auto_takeover::AutoTakeoverPayload;
use swivox_backend::gemini_commands::{self, StandardPluginWorkspaceSnapshot};
use swivox_backend::lamplighter_commands;
use swivox_backend::plugin_commands;
use swivox_core::lamplighter::{LamplighterConfig, LamplighterSnapshot};
use swivox_core::network_proxies::{ClientProxyAssignments, NetworkProxySnapshot};
use swivox_core::plugin_installer::PluginSourceConfig;
use swivox_core::plugin_registry::PluginCatalogItem;
use swivox_plugin_api::{
    StandardMcpServerEntry, StandardMcpSnapshot, StandardOAuthStartSession, StandardSkillRepoEntry,
    StandardSkillsSnapshot,
};
use swivox_backend::commands::{
    self, BindRelayOfficialAccountRequest, CcsProvidersPayload, CodexMultiInstance,
    CodexMultiInstanceRequest, CodexMultiLaunchRequest, CompleteOfficialOAuthRequest,
    ContextDeleteRequest, ContextEntryRequest, ContextSettingsRequest, DeleteLocalSessionRequest,
    ImportOfficialAccountsRequest, LaunchRequest, ListLocalSessionsRequest, LocalSessionsPayload,
    LogRequest, LogsPayload, McpImportPreviewPayload, McpImportRequest, NativeBrowserDiagnostics,
    OverviewPayload, ProviderDoctorPayload, RelayFilesPayload, RelayProfileSwitchRequest,
    RemoveEnvConflictsRequest, SaveRelayFileRequest, SkillsPayload,
    SubmitOfficialOAuthCallbackRequest, ToolEntry, UpdateOfficialAccountRequest, WatcherPayload,
};
use swivox_backend::i18n::{self, Language, t};
use swivox_backend::phase2_rules::{
    multi_launch_instance_failure, multi_launch_instance_running, should_display_multi_instance,
};
use swivox_backend::phase3_rules::{
    PROVIDER_PRESETS, ProviderViewKind, create_aggregate_draft, create_custom_relay_profile,
    create_preset_relay_profile, duplicate_relay_profile, move_relay_profile_in_view,
    relay_provider_view, remove_relay_profile, upsert_relay_profile_into_settings,
};
use swivox_backend::phase4_rules::SessionGroupMode;
use swivox_backend::phase5_rules::{
    AgentCacheReportView, MarketCatalogView, MarketFilter, MarketScriptView, MarketSource,
    UpdateCheckView, UserScriptInventoryView, parse_agent_cache_scan_payload,
    parse_plugin_market_catalog, parse_script_market_list, parse_user_script_inventory,
    recommended_cache_selection,
};
use swivox_backend::ui_prefs::{self, UiPreferences, UiThemeMode};
use swivox_core::env_conflicts::EnvConflict;
use swivox_core::official_accounts::{
    OAuthLoginStartResponse, OfficialAccountView, OfficialAccountsSnapshot,
};
use swivox_core::provider_import::ProviderImportRequest;
use swivox_core::relay_config::CodexContextEntry;
use swivox_core::relay_environment::RelayEnvironmentReport;
use swivox_core::settings::{AggregateRelayProfile, BackendSettings, RelayMode, RelayProfile};
use swivox_core::skills::SkillRepo;
use swivox_core::tools::ToolId;
use swivox_data::{LocalSession, SessionIndexCleanupPreview};
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::*;

use crate::routes::{Route, StatusTone, destination_from_navigation_intent, status_tone};
use crate::widgets::apply_cjk_typography;

#[derive(Debug, Clone)]
pub struct InlineNotice {
    pub title: String,
    pub message: String,
    pub tone: StatusTone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultiPollOutcome {
    Ready,
    Failed,
    Pending,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum RelaySubscreen {
    #[default]
    List,
    Catalog,
    Editor {
        profile_id: String,
        is_new: bool,
    },
}

#[derive(Debug, Clone)]
pub struct RelayEditorSeed {
    pub seq: u64,
    pub profile: RelayProfile,
    pub aggregate: Option<AggregateRelayProfile>,
    pub is_new: bool,
}

#[derive(Debug, Clone)]
pub enum PendingThirdPartyPluginTrust {
    Catalog {
        plugin_id: String,
        name: String,
        vendor: String,
        source_label: String,
    },
    Url {
        url: String,
        sha256: Option<String>,
    },
    LocalPath {
        path: PathBuf,
    },
}

#[derive(Debug, Clone)]
pub enum PendingActionConfirm {
    // 1. 客户端进程停止 / 重启 / 接管
    StopCodex,
    RestartCodex,
    StopStandardPluginTarget {
        target: String,
        label: String,
    },
    RestartStandardPluginTarget {
        target: String,
        label: String,
        clean_conflict: bool,
    },
    StopMultiInstance {
        instance_id: String,
        label: String,
    },
    RestartMultiInstance {
        instance_id: String,
        label: String,
    },
    TriggerTakeoverNow,

    // 2. 配置删除 / 卸载 / 清空 / 覆写同步
    DeleteMcpEntry {
        id: String,
    },
    SyncMcpToLive {
        managed_count: usize,
        live_count: usize,
    },
    UninstallSkill {
        id: String,
        name: String,
    },
    DeleteSkillRepo {
        key: String,
    },
    RestoreSkillBackup {
        backup_id: String,
        label: String,
    },
    DeleteSkillBackup {
        backup_id: String,
        label: String,
    },
    DeleteUserScript {
        key: String,
        name: String,
    },
    RemoveProxyNode {
        node_id: String,
        name: String,
        url: String,
    },
    ClearAppLogs,

    // 3. 系统环境 / 插件自定义动作 / 索引与配置批量重写 / 手动点火
    RemoveAllEnvConflicts {
        summary: String,
    },
    CustomPluginAction {
        action_id: String,
        title: String,
        body: String,
        confirm_label: String,
    },
    ResetImageOverlay,
    RepairSessionIndex,
    ApplyStaleSessionCleanup {
        count: usize,
    },
    SyncHistoryProviders,
    ManualIgniteLamplighter {
        group_key: String,
        display_label: String,
        effective_proxy: String,
    },
    ReauthOfficialAccount {
        account: Box<OfficialAccountView>,
    },
    ReauthStandardPluginAccount {
        account_id: String,
        email: String,
        client_key: String,
    },
    DeleteStandardMcpEntry {
        id: String,
    },
    UninstallStandardSkill {
        id: String,
        name: String,
    },
    DeleteStandardSkillRepo {
        key: String,
    },
    RestoreStandardSkillBackup {
        backup_id: String,
        label: String,
    },
    DeleteStandardSkillBackup {
        backup_id: String,
        label: String,
    },
    RollbackProviderPlugin {
        plugin_id: String,
        name: String,
        target_version: String,
    },
}

pub struct AppStore {
    pub tokio_handle: tokio::runtime::Handle,
    pub prefs: UiPreferences,
    pub route: Route,
    pub last_workspace_route: Route,
    pub global_origin_was_plugin_center: bool,
    pub active_tool: String,
    pub tool_entries: Vec<ToolEntry>,
    pub overview: Option<OverviewPayload>,
    pub settings: BackendSettings,
    pub relay_environment: Option<RelayEnvironmentReport>,
    pub launch_pending: bool,
    pub env_refreshing: bool,
    pub notice: Option<InlineNotice>,
    pub notice_seq: u64,

    // 官方账号管理状态
    pub official_snapshot: Option<OfficialAccountsSnapshot>,
    pub official_loading: bool,
    pub official_search_query: String,
    pub official_page: usize,
    pub oauth_session: Option<OAuthLoginStartResponse>,
    pub oauth_waiting: bool,
    pub oauth_reauth_target: Option<(String, String)>,
    pub import_open: bool,
    pub importing_official: bool,
    pub official_export_modal_open: bool,
    pub official_export_selected_ids: HashSet<String>,
    pub official_export_saving: bool,
    pub switching_account_id: Option<String>,
    pub refreshing_quota_id: Option<String>,
    pub editing_account_id: Option<String>,
    pub official_edit_proxy_mode: String,
    pub open_binding_dropdown_for: Option<String>,
    pub use_confirm_account: Option<OfficialAccountView>,
    pub delete_confirm_account: Option<OfficialAccountView>,

    // Codex 多开状态
    pub multi_instances: Vec<CodexMultiInstance>,
    pub multi_instances_loading: bool,
    pub multi_launch_pending: Option<String>,
    pub multi_action_pending: Option<String>,

    // 供应商切换与 Profile 详情编辑状态 (Phase 3)
    pub relay_view_tab: ProviderViewKind,
    pub relay_subscreen: RelaySubscreen,
    pub relay_catalog_query: String,
    pub relay_editor_seed: Option<RelayEditorSeed>,
    pub relay_editor_seq: u64,
    pub use_confirm_relay_id: Option<String>,
    pub delete_confirm_relay_id: Option<String>,
    pub env_conflicts: Vec<EnvConflict>,
    pub ccs_providers: Option<CcsProvidersPayload>,
    pub ccs_import_open: bool,
    pub pending_provider_import: Option<ProviderImportRequest>,
    pub relay_switching: bool,
    pub testing_profile_id: Option<String>,
    pub doctor_running: bool,
    pub doctor_result: Option<ProviderDoctorPayload>,
    pub fetching_models: bool,
    pub fetched_models_seq: u64,
    pub last_fetched_models: Option<(u64, Vec<String>, std::collections::HashMap<String, u64>)>,
    pub relay_files: Option<RelayFilesPayload>,
    #[cfg(feature = "visual-audit")]
    pub relay_audit_dropdown: Option<&'static str>,

    // Phase 4：全局管理 (MCP / Skills / 会话管理)
    pub mcp_entries: Vec<CodexContextEntry>,
    pub mcp_live_entries: Vec<CodexContextEntry>,
    pub mcp_search_query: String,
    pub mcp_import_open: bool,
    pub mcp_import_preview: Option<McpImportPreviewPayload>,
    pub mcp_editor_open: bool,
    pub mcp_editor_seq: u64,
    pub mcp_editor_seed: Option<(u64, String, String, bool)>, // (seq, id, toml_body, is_new)

    pub skills_payload: Option<SkillsPayload>,
    pub skills_loading: bool,
    pub skills_busy_id: Option<String>,
    pub skills_search_query: String,
    pub skills_filter_tab: &'static str, // "all" | "installed" | "updates"
    pub skills_repos_open: bool,

    pub sessions_payload: Option<LocalSessionsPayload>,
    pub sessions_loading: bool,
    pub sessions_search_query: String,
    pub sessions_group_mode: SessionGroupMode,
    pub session_delete_confirm: Option<LocalSession>,
    pub session_repair_busy: bool,
    pub session_cleanup_preview: Option<SessionIndexCleanupPreview>,

    // Phase 5：扩展与系统页 (Enhance / UserScripts / PluginMarket / AgentCache / Maintenance / About / Settings)
    pub enhance_tab: &'static str, // "general" | "stepwise" | "dictation" | "overlay" | "browser"
    pub sensevoice_status: serde_json::Value,
    pub sensevoice_downloading: bool,
    pub stepwise_testing: bool,
    pub native_browser_diag: Option<NativeBrowserDiagnostics>,

    pub user_scripts_inventory: UserScriptInventoryView,
    pub market_scripts: Vec<MarketScriptView>,
    pub script_market_loading: bool,
    pub script_installing_id: Option<String>,

    pub plugin_source: MarketSource,
    pub plugin_filter: MarketFilter,
    pub plugin_query: String,
    pub plugin_page: usize,
    pub plugin_catalog_public: Option<MarketCatalogView>,
    pub plugin_catalog_full: Option<MarketCatalogView>,
    pub plugin_loading: bool,
    pub plugin_installing_id: Option<String>,

    pub cache_report: Option<AgentCacheReportView>,
    pub cache_selected_ids: HashSet<String>,
    pub cache_scanning: bool,
    pub cache_cleaning: bool,
    pub cache_confirm_open: bool,

    pub watcher_state: Option<WatcherPayload>,
    pub auto_takeover_state: Option<AutoTakeoverPayload>,
    pub shortcuts_repairing: bool,
    pub provider_sync_busy: bool,

    pub logs_payload: Option<LogsPayload>,
    pub update_info: Option<UpdateCheckView>,
    pub checking_update: bool,
    pub installing_update: bool,

    pub proxy_testing_targets: HashSet<String>,
    pub reset_confirm_open: bool,
    pub pending_action_confirm: Option<PendingActionConfirm>,
    pub network_proxy_snapshot: NetworkProxySnapshot,

    // 插件中心状态
    pub provider_plugins: Vec<PluginCatalogItem>,
    pub plugin_sources: Vec<PluginSourceConfig>,
    pub plugin_catalog_refreshing: bool,
    pub plugin_3p_modal_open: bool,
    pub plugin_3p_modal_tab: &'static str,
    pub pending_3p_plugin_trust: Option<PendingThirdPartyPluginTrust>,
    pub plugin_uninstall_confirm: Option<(String, String)>,
    pub plugin_uninstall_purge_data: bool,

    // 通用标准服务商插件工作区状态（Antigravity / Gemini / 第三方插件）
    pub std_plugin_snapshot: Option<StandardPluginWorkspaceSnapshot>,
    pub std_accounts_loading: bool,
    pub std_plugin_launch_pending: bool,
    pub std_gemini_watch_seq: u64,
    pub std_accounts_search_query: String,
    pub std_oauth_session: Option<StandardOAuthStartSession>,
    pub std_oauth_waiting: bool,
    pub std_oauth_manual_submitting: bool,
    pub std_oauth_reauth_target: Option<(String, String)>,
    pub std_import_open: bool,
    pub std_export_modal_open: bool,
    pub std_export_selected_ids: HashSet<String>,
    pub std_export_saving: bool,
    pub std_switching_id: Option<String>,
    pub std_refreshing_id: Option<String>,
    pub std_editing_id: Option<String>,
    pub std_edit_proxy_mode: String,
    pub std_edit_disabled: bool,
    pub std_delete_confirm_id: Option<String>,
    pub std_mcp_snapshot: Option<StandardMcpSnapshot>,
    pub std_mcp_search_query: String,
    pub std_mcp_editor_open: bool,
    pub std_mcp_editor_seed: Option<(u64, StandardMcpServerEntry, bool)>,
    pub std_mcp_editor_seq: u64,
    pub std_mcp_import_open: bool,
    pub std_mcp_syncing: bool,
    pub std_skills_snapshot: Option<StandardSkillsSnapshot>,
    pub std_skills_loading: bool,
    pub std_skills_busy_id: Option<String>,
    pub std_skills_search_query: String,
    pub std_skills_filter_tab: &'static str,
    pub std_skills_repos_open: bool,

    // Lamplighter（点灯人）状态
    pub lamplighter_snapshot: Option<LamplighterSnapshot>,
    pub lamplighter_loading: bool,
    pub lamplighter_igniting_key: Option<String>,
    pub lamplighter_tab: &'static str,
    pub lamplighter_history_hours: u64,
    pub lamplighter_window_filter: String,
    pub lamplighter_hide_emails: bool,
    pub lamplighter_client_override: Option<String>,
    pub lamplighter_config_version: u64,
    pub lamplighter_last_seen_revision: u64,
}

impl AppStore {
    pub fn new(tokio_handle: tokio::runtime::Handle, prefs: UiPreferences) -> Self {
        let plugins_res = plugin_commands::list_provider_plugins();
        let provider_plugins = plugins_res.payload.plugins;
        let plugin_sources = plugins_res.payload.sources;
        let tools_res = plugins_res.payload.tools_payload;
        let active_tool = tools_res.active_tool;
        let tool_entries = tools_res.tools;
        let initial_route = if active_tool.is_empty() {
            Route::PluginCenter
        } else {
            Route::Overview
        };
        let loaded_settings_res = commands::load_settings();
        let settings = loaded_settings_res.payload.settings;
        let user_scripts_inventory =
            parse_user_script_inventory(&loaded_settings_res.payload.user_scripts);
        let official_snapshot = Some(commands::load_official_accounts().payload);
        let env_conflicts = commands::check_env_conflicts().payload.conflicts;
        let pending_provider_import = commands::load_pending_provider_import().payload.pending;

        // 默认定位到当前激活供应商所在的分区标签页
        let agg_map: std::collections::HashMap<String, AggregateRelayProfile> = settings
            .aggregate_relay_profiles
            .iter()
            .map(|a| (a.id.clone(), a.clone()))
            .collect();
        let initial_tab = settings
            .relay_profiles
            .iter()
            .find(|p| p.id == settings.active_relay_id)
            .map(|p| relay_provider_view(p, &agg_map))
            .unwrap_or(ProviderViewKind::Direct);

        Self {
            tokio_handle,
            prefs,
            route: initial_route,
            last_workspace_route: Route::Overview,
            global_origin_was_plugin_center: initial_route == Route::PluginCenter,
            active_tool: active_tool.clone(),
            tool_entries,
            overview: None,
            settings,
            relay_environment: None,
            launch_pending: false,
            env_refreshing: false,
            notice: None,
            notice_seq: 0,

            official_snapshot,
            official_loading: false,
            official_search_query: String::new(),
            official_page: 1,
            oauth_session: None,
            oauth_waiting: false,
            oauth_reauth_target: None,
            import_open: false,
            importing_official: false,
            official_export_modal_open: false,
            official_export_selected_ids: HashSet::new(),
            official_export_saving: false,
            switching_account_id: None,
            refreshing_quota_id: None,
            editing_account_id: None,
            official_edit_proxy_mode: "inherit".to_string(),
            open_binding_dropdown_for: None,
            use_confirm_account: None,
            delete_confirm_account: None,

            multi_instances: Vec::new(),
            multi_instances_loading: false,
            multi_launch_pending: None,
            multi_action_pending: None,

            relay_view_tab: initial_tab,
            relay_subscreen: RelaySubscreen::List,
            relay_catalog_query: String::new(),
            relay_editor_seed: None,
            relay_editor_seq: 0,
            use_confirm_relay_id: None,
            delete_confirm_relay_id: None,
            env_conflicts,
            ccs_providers: None,
            ccs_import_open: false,
            pending_provider_import,
            relay_switching: false,
            testing_profile_id: None,
            doctor_running: false,
            doctor_result: None,
            fetching_models: false,
            fetched_models_seq: 0,
            last_fetched_models: None,
            relay_files: None,
            #[cfg(feature = "visual-audit")]
            relay_audit_dropdown: None,

            mcp_entries: Vec::new(),
            mcp_live_entries: Vec::new(),
            mcp_search_query: String::new(),
            mcp_import_open: false,
            mcp_import_preview: None,
            mcp_editor_open: false,
            mcp_editor_seq: 0,
            mcp_editor_seed: None,

            skills_payload: None,
            skills_loading: false,
            skills_busy_id: None,
            skills_search_query: String::new(),
            skills_filter_tab: "all",
            skills_repos_open: false,

            sessions_payload: None,
            sessions_loading: false,
            sessions_search_query: String::new(),
            sessions_group_mode: SessionGroupMode::Project,
            session_delete_confirm: None,
            session_repair_busy: false,
            session_cleanup_preview: None,

            enhance_tab: "general",
            sensevoice_status: commands::dictation_local_model_status(),
            sensevoice_downloading: false,
            stepwise_testing: false,
            native_browser_diag: None,

            user_scripts_inventory,
            market_scripts: Vec::new(),
            script_market_loading: false,
            script_installing_id: None,

            plugin_source: MarketSource::Public,
            plugin_filter: MarketFilter::All,
            plugin_query: String::new(),
            plugin_page: 0,
            plugin_catalog_public: None,
            plugin_catalog_full: None,
            plugin_loading: false,
            plugin_installing_id: None,

            cache_report: None,
            cache_selected_ids: HashSet::new(),
            cache_scanning: false,
            cache_cleaning: false,
            cache_confirm_open: false,

            watcher_state: Some(commands::load_watcher_state().payload),
            auto_takeover_state: Some(commands::load_auto_takeover_state().payload),
            shortcuts_repairing: false,
            provider_sync_busy: false,

            logs_payload: None,
            update_info: None,
            checking_update: false,
            installing_update: false,

            proxy_testing_targets: HashSet::new(),
            reset_confirm_open: false,
            pending_action_confirm: None,
            network_proxy_snapshot: commands::load_network_proxies().payload,

            provider_plugins,
            plugin_sources,
            plugin_catalog_refreshing: false,
            plugin_3p_modal_open: false,
            plugin_3p_modal_tab: "package",
            pending_3p_plugin_trust: None,
            plugin_uninstall_confirm: None,
            plugin_uninstall_purge_data: false,

            std_plugin_snapshot: None,
            std_accounts_loading: false,
            std_plugin_launch_pending: false,
            std_gemini_watch_seq: 0,
            std_accounts_search_query: String::new(),
            std_oauth_session: None,
            std_oauth_waiting: false,
            std_oauth_manual_submitting: false,
            std_oauth_reauth_target: None,
            std_import_open: false,
            std_export_modal_open: false,
            std_export_selected_ids: HashSet::new(),
            std_export_saving: false,
            std_switching_id: None,
            std_refreshing_id: None,
            std_editing_id: None,
            std_edit_proxy_mode: "inherit".to_string(),
            std_edit_disabled: false,
            std_delete_confirm_id: None,
            std_mcp_snapshot: None,
            std_mcp_search_query: String::new(),
            std_mcp_editor_open: false,
            std_mcp_editor_seed: None,
            std_mcp_editor_seq: 0,
            std_mcp_import_open: false,
            std_mcp_syncing: false,
            std_skills_snapshot: None,
            std_skills_loading: false,
            std_skills_busy_id: None,
            std_skills_search_query: String::new(),
            std_skills_filter_tab: "all",
            std_skills_repos_open: false,

            lamplighter_snapshot: Some(
                lamplighter_commands::load_lamplighter_client_snapshot(
                    (!active_tool.is_empty()).then(|| active_tool.clone()),
                    12,
                )
                .payload
                .snapshot,
            ),
            lamplighter_loading: false,
            lamplighter_igniting_key: None,
            lamplighter_tab: "overview",
            lamplighter_history_hours: 12,
            lamplighter_window_filter: "all".to_string(),
            lamplighter_hide_emails: false,
            lamplighter_client_override: None,
            lamplighter_config_version: 0,
            lamplighter_last_seen_revision: swivox_core::lamplighter::snapshot_revision(),
        }
    }

    pub fn codex_app_running(&self) -> bool {
        self.overview
            .as_ref()
            .is_some_and(|ov| ov.runtime_health.codex_app.status == "running")
    }

    pub fn spawn_tokio<T, Fut, F>(&self, cx: &mut Context<Self>, fut: Fut, on_done: F)
    where
        T: Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
        F: FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tokio_handle.spawn(async move {
            let output = fut.await;
            let _ = tx.send(output);
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                let _ = this.update(cx, |store, cx| {
                    on_done(store, result, cx);
                });
            }
        })
        .detach();
    }

    pub fn set_notice(
        &mut self,
        title: impl Into<String>,
        message: impl Into<String>,
        status: &str,
        cx: &mut Context<Self>,
    ) {
        let tone = status_tone(status);
        self.notice_seq = self.notice_seq.wrapping_add(1);
        let seq = self.notice_seq;
        self.notice = Some(InlineNotice {
            title: title.into(),
            message: t(&message.into()),
            tone,
        });
        cx.notify();

        let ttl_ms = match tone {
            StatusTone::Bad => 7000,
            StatusTone::Good | StatusTone::Warn => 4200,
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(ttl_ms))
                .await;
            let _ = this.update(cx, |store, cx| {
                if store.notice_seq == seq {
                    store.notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn clear_notice(&mut self, cx: &mut Context<Self>) {
        self.notice_seq = self.notice_seq.wrapping_add(1);
        self.notice = None;
        cx.notify();
    }

    pub fn initialize(&mut self, cx: &mut Context<Self>) {
        self.consume_pending_navigation(cx);
        self.refresh_provider_plugins_remote(false, cx);
        if swivox_core::plugin_registry::is_plugin_enabled("codex") {
            self.refresh_overview(false, cx);
            self.refresh_relay_environment(false, cx);
        }
        if !self.active_tool.is_empty() && self.active_tool != "codex" {
            self.refresh_standard_plugin_workspace(cx);
        }
        // 轻量订阅点灯人快照版本号：后台轮询或定时点火完成时自动同步当前打开的点灯人页面
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(2))
                    .await;
                let rev = swivox_core::lamplighter::snapshot_revision();
                let keep_running = this.update(cx, |store, cx| {
                    if rev != store.lamplighter_last_seen_revision {
                        store.lamplighter_last_seen_revision = rev;
                        if store.route == Route::Lamplighter {
                            store.reload_lamplighter_local(cx);
                        }
                    }
                });
                if keep_running.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub fn consume_pending_navigation(&mut self, cx: &mut Context<Self>) {
        let pending_url = commands::load_pending_provider_import().payload.pending;
        if pending_url.is_some() {
            self.pending_provider_import = pending_url;
            self.navigate(Route::Relay, cx);
            return;
        }
        if let Ok(Some(intent)) = commands::consume_pending_manager_navigation() {
            let target = destination_from_navigation_intent(&intent);
            self.navigate(target, cx);
        }
    }

    fn reset_standard_plugin_transient_state(&mut self, cancel_prev_plugin: Option<String>) {
        if (self.std_oauth_waiting || self.std_oauth_session.is_some())
            && let Some(prev_pid) = cancel_prev_plugin.filter(|id| !id.is_empty() && id != "codex")
        {
            self.tokio_handle.spawn(async move {
                gemini_commands::cancel_standard_plugin_oauth(prev_pid).await;
            });
        }
        self.std_plugin_snapshot = None;
        self.std_accounts_loading = false;
        self.std_plugin_launch_pending = false;
        self.std_accounts_search_query.clear();
        self.std_oauth_session = None;
        self.std_oauth_waiting = false;
        self.std_oauth_manual_submitting = false;
        self.std_oauth_reauth_target = None;
        self.std_import_open = false;
        self.std_export_modal_open = false;
        self.std_export_selected_ids.clear();
        self.std_export_saving = false;
        self.std_switching_id = None;
        self.std_refreshing_id = None;
        self.std_editing_id = None;
        self.std_delete_confirm_id = None;
        self.std_mcp_snapshot = None;
        self.std_mcp_search_query.clear();
        self.std_mcp_editor_open = false;
        self.std_mcp_import_open = false;
        self.std_mcp_syncing = false;
        self.std_skills_snapshot = None;
        self.std_skills_loading = false;
        self.std_skills_busy_id = None;
        self.std_skills_search_query.clear();
        self.std_skills_repos_open = false;
    }

    pub fn navigate(&mut self, next: Route, cx: &mut Context<Self>) {
        if let Some(req_tool) = next.required_tool() {
            if !swivox_core::plugin_registry::is_plugin_enabled(req_tool) {
                self.global_origin_was_plugin_center = true;
                self.route = Route::PluginCenter;
                self.refresh_provider_plugins_local(cx);
                self.set_notice(
                    t("插件中心"),
                    t("请先在「插件中心」下载安装并开启对应服务商插件。"),
                    "paused",
                    cx,
                );
                return;
            }
            if self.active_tool != req_tool {
                let prev = self.active_tool.clone();
                self.reset_standard_plugin_transient_state(Some(prev));
                self.active_tool = req_tool.to_string();
                cx.notify();
            }
        }
        if next == Route::PluginCenter {
            self.global_origin_was_plugin_center = true;
        } else if !next.is_global() {
            self.global_origin_was_plugin_center = false;
            self.last_workspace_route = next;
        }
        if self.route != next {
            self.route = next;
            self.open_binding_dropdown_for = None;
            cx.notify();
        }
        match next {
            Route::PluginCenter => {
                self.refresh_provider_plugins_local(cx);
                self.refresh_provider_plugins_remote(false, cx);
            }
            Route::Overview => {
                if self.active_tool == "codex" {
                    self.refresh_overview(false, cx);
                } else if !self.active_tool.is_empty() {
                    self.refresh_standard_plugin_workspace(cx);
                } else {
                    self.refresh_provider_plugins_local(cx);
                }
            }
            Route::RelayEnvironment => self.refresh_relay_environment(false, cx),
            Route::GeminiAccounts | Route::GeminiEnhance => {
                self.network_proxy_snapshot = commands::load_network_proxies().payload;
                self.refresh_standard_plugin_workspace(cx);
            }
            Route::GeminiMcp => {
                self.refresh_standard_mcp(cx);
            }
            Route::GeminiSkills => {
                let snap_matches = self
                    .std_plugin_snapshot
                    .as_ref()
                    .is_some_and(|s| s.plugin_id == self.active_tool);
                if self.std_skills_snapshot.is_none() || !snap_matches {
                    self.refresh_standard_skills(false, cx);
                }
            }
            Route::Lamplighter => {
                self.network_proxy_snapshot = commands::load_network_proxies().payload;
                self.reload_lamplighter_local(cx);
                if self
                    .lamplighter_snapshot
                    .as_ref()
                    .is_none_or(|s| s.last_poll_at == 0 && s.groups.is_empty())
                {
                    self.refresh_lamplighter_silent(cx);
                }
            }
            Route::OfficialAccounts => {
                self.network_proxy_snapshot = commands::load_network_proxies().payload;
                self.refresh_settings_silent(cx);
                self.refresh_official_accounts(false, cx);
            }
            Route::Relay => {
                self.refresh_relay_page(false, cx);
            }
            Route::MultiLaunch => {
                self.refresh_settings_silent(cx);
                self.refresh_official_accounts(false, cx);
                self.refresh_multi_instances(false, cx);
            }
            Route::Context => self.refresh_mcp_page(false, cx),
            Route::Skills => self.load_local_skills(cx),
            Route::Sessions => self.refresh_sessions(false, false, cx),
            Route::Enhance => {
                self.network_proxy_snapshot = commands::load_network_proxies().payload;
                self.refresh_enhance_page(cx);
            }
            Route::UserScripts => self.refresh_user_scripts_page(false, cx),
            Route::PluginMarket => {
                if self.plugin_catalog_public.is_none() {
                    self.load_plugin_market(self.plugin_source, false, cx);
                }
            }
            Route::AgentCache => {
                if self.cache_report.is_none() {
                    self.scan_agent_cache_now(cx);
                }
            }
            Route::Maintenance => self.refresh_maintenance_page(false, cx),
            Route::About => self.refresh_about_page(false, cx),
            Route::Settings => {
                self.refresh_settings_silent(cx);
                self.watcher_state = Some(commands::load_watcher_state().payload);
                self.network_proxy_snapshot = commands::load_network_proxies().payload;
                self.official_snapshot = Some(commands::load_official_accounts().payload);
                cx.notify();
            }
        }
    }

    pub fn active_lamplighter_client_id(&self) -> String {
        let supported = swivox_core::lamplighter::active_isolated_client_ids();
        if let Some(ref ov) = self.lamplighter_client_override
            && (supported.iter().any(|id| id == ov)
                || self.tool_entries.iter().any(|t| &t.id == ov))
        {
            return ov.clone();
        }
        if !self.active_tool.is_empty()
            && (supported.iter().any(|id| id == &self.active_tool)
                || self.tool_entries.iter().any(|t| t.id == self.active_tool))
        {
            return self.active_tool.clone();
        }
        supported
            .first()
            .cloned()
            .or_else(|| self.tool_entries.first().map(|t| t.id.clone()))
            .unwrap_or_default()
    }

    pub fn set_lamplighter_client_override(&mut self, client_id: String, cx: &mut Context<Self>) {
        self.lamplighter_client_override = Some(client_id);
        self.reload_lamplighter_local(cx);
        if self
            .lamplighter_snapshot
            .as_ref()
            .is_none_or(|s| s.last_poll_at == 0 && s.groups.is_empty())
        {
            self.refresh_lamplighter_silent(cx);
        }
    }

    pub fn dismiss_all_confirm_modals(&mut self, cx: &mut Context<Self>) {
        self.use_confirm_account = None;
        self.delete_confirm_account = None;
        self.editing_account_id = None;
        self.official_export_modal_open = false;
        self.use_confirm_relay_id = None;
        self.delete_confirm_relay_id = None;
        self.std_delete_confirm_id = None;
        self.std_editing_id = None;
        self.std_export_modal_open = false;
        self.std_import_open = false;
        self.std_mcp_editor_open = false;
        self.std_mcp_import_open = false;
        self.std_skills_repos_open = false;
        self.plugin_3p_modal_open = false;
        self.pending_3p_plugin_trust = None;
        self.plugin_uninstall_confirm = None;
        self.reset_confirm_open = false;
        self.session_delete_confirm = None;
        self.cache_confirm_open = false;
        self.pending_action_confirm = None;
        cx.notify();
    }

    pub fn request_action_confirm(&mut self, action: PendingActionConfirm, cx: &mut Context<Self>) {
        self.pending_action_confirm = Some(action);
        cx.notify();
    }

    pub fn execute_confirmed_action(
        &mut self,
        action: PendingActionConfirm,
        cx: &mut Context<Self>,
    ) {
        self.pending_action_confirm = None;
        cx.notify();
        match action {
            PendingActionConfirm::StopCodex => self.stop_codex(cx),
            PendingActionConfirm::RestartCodex => self.restart_codex(cx),
            PendingActionConfirm::StopStandardPluginTarget { target, .. } => {
                self.stop_standard_plugin_target_now(target, cx)
            }
            PendingActionConfirm::RestartStandardPluginTarget {
                target,
                clean_conflict,
                ..
            } => self.launch_standard_plugin_target_now(target, true, clean_conflict, cx),
            PendingActionConfirm::StopMultiInstance { instance_id, .. } => {
                self.stop_multi_instance(instance_id, cx)
            }
            PendingActionConfirm::RestartMultiInstance { instance_id, .. } => {
                self.restart_multi_instance(instance_id, cx)
            }
            PendingActionConfirm::TriggerTakeoverNow => self.trigger_takeover_now(cx),
            PendingActionConfirm::DeleteMcpEntry { id } => self.delete_mcp_entry(id, cx),
            PendingActionConfirm::SyncMcpToLive { .. } => self.sync_mcp_to_live(cx),
            PendingActionConfirm::UninstallSkill { id, .. } => self.uninstall_skill_by_id(id, cx),
            PendingActionConfirm::DeleteSkillRepo { key } => {
                self.delete_skill_repo_by_key(key, cx)
            }
            PendingActionConfirm::RestoreSkillBackup { backup_id, .. } => {
                self.restore_skill_from_backup(backup_id, cx)
            }
            PendingActionConfirm::DeleteSkillBackup { backup_id, .. } => {
                self.delete_skill_backup_by_id(backup_id, cx)
            }
            PendingActionConfirm::DeleteUserScript { key, .. } => {
                self.delete_local_user_script(key, cx)
            }
            PendingActionConfirm::RemoveProxyNode { node_id, .. } => {
                self.remove_proxy_node(node_id, cx)
            }
            PendingActionConfirm::ClearAppLogs => self.clear_app_logs(cx),
            PendingActionConfirm::RemoveAllEnvConflicts { .. } => {
                self.remove_all_env_conflicts(cx)
            }
            PendingActionConfirm::CustomPluginAction { action_id, .. } => {
                self.invoke_standard_plugin_custom_action(action_id, None, cx)
            }
            PendingActionConfirm::ResetImageOverlay => self.reset_image_overlay(cx),
            PendingActionConfirm::RepairSessionIndex => self.run_repair_session_index(cx),
            PendingActionConfirm::ApplyStaleSessionCleanup { .. } => {
                self.apply_stale_session_cleanup(cx)
            }
            PendingActionConfirm::SyncHistoryProviders => self.sync_history_providers_now(cx),
            PendingActionConfirm::ManualIgniteLamplighter { group_key, .. } => {
                self.manual_ignite_lamplighter_group(group_key, cx)
            }
            PendingActionConfirm::ReauthOfficialAccount { account } => {
                self.start_official_reauth(*account, cx)
            }
            PendingActionConfirm::ReauthStandardPluginAccount {
                account_id,
                email,
                client_key,
            } => self.start_standard_plugin_reauth(account_id, email, client_key, cx),
            PendingActionConfirm::DeleteStandardMcpEntry { id } => {
                self.delete_standard_mcp_entry(id, cx)
            }
            PendingActionConfirm::UninstallStandardSkill { id, .. } => {
                self.uninstall_standard_skill_by_id(id, cx)
            }
            PendingActionConfirm::DeleteStandardSkillRepo { key } => {
                self.delete_standard_skill_repo_by_key(key, cx)
            }
            PendingActionConfirm::RestoreStandardSkillBackup { backup_id, .. } => {
                self.restore_standard_skill_from_backup(backup_id, cx)
            }
            PendingActionConfirm::DeleteStandardSkillBackup { backup_id, .. } => {
                self.delete_standard_skill_backup_by_id(backup_id, cx)
            }
            PendingActionConfirm::RollbackProviderPlugin { plugin_id, .. } => {
                self.rollback_provider_plugin(plugin_id, cx)
            }
        }
    }

    pub fn refresh_settings_silent(&mut self, cx: &mut Context<Self>) {
        let loaded = commands::load_settings();
        if loaded.status == "ok" {
            self.settings = loaded.payload.settings;
            cx.notify();
        }
    }

    pub fn switch_tool(&mut self, tool_id: String, cx: &mut Context<Self>) {
        if tool_id == self.active_tool {
            // 点击当前已聚焦的工作区图标时，支持从任意全局页面或子路由直接回到首页（概览）。
            if self.route != Route::Overview {
                self.navigate(Route::Overview, cx);
            }
            return;
        }
        let Some(entry) = self.tool_entries.iter().find(|e| e.id == tool_id) else {
            return;
        };
        if !entry.switchable {
            return;
        }
        let prev_tool = self.active_tool.clone();
        self.reset_standard_plugin_transient_state(Some(prev_tool));
        self.active_tool = tool_id.clone();
        self.global_origin_was_plugin_center = false;
        if let Ok(parsed) =
            serde_json::from_value::<ToolId>(serde_json::Value::String(tool_id.clone()))
        {
            self.settings.active_tool = parsed;
            let saved = commands::save_settings(self.settings.clone());
            if saved.status == "ok" {
                self.settings = saved.payload.settings;
            }
        }
        self.lamplighter_client_override = None;
        let tools_res = commands::list_tools();
        self.tool_entries = tools_res.payload.tools;
        self.reload_lamplighter_local(cx);
        let target_route =
            if self.route.is_global() || !self.route.visible_for_tool(&self.active_tool) {
                Route::Overview
            } else {
                self.route
            };
        self.navigate(target_route, cx);
    }

    pub fn toggle_theme(&mut self, cx: &mut Context<Self>) {
        self.prefs.theme = self.prefs.theme.toggled();
        let _ = ui_prefs::save_ui_preferences(&self.prefs);
        let mode = match self.prefs.theme {
            UiThemeMode::Dark => ThemeMode::Dark,
            UiThemeMode::Light => ThemeMode::Light,
        };
        Theme::change(mode, None, cx);
        apply_cjk_typography(cx);
        cx.refresh_windows();
        cx.notify();
    }

    pub fn toggle_language(&mut self, cx: &mut Context<Self>) {
        let next: Language = self.prefs.language.toggled();
        self.prefs.language = next;
        i18n::set_language(next);
        let _ = ui_prefs::save_ui_preferences(&self.prefs);
        cx.notify();
        cx.refresh_windows();
    }

    pub fn set_start_to_tray(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.prefs.start_to_tray = enabled;
        match ui_prefs::save_ui_preferences(&self.prefs) {
            Ok(()) => {
                let msg = if enabled {
                    t("已开启启动到托盘（下次启动时静默驻留系统托盘）")
                } else {
                    t("已关闭启动到托盘（下次启动时直接显示主窗口）")
                };
                self.set_notice(t("启动到托盘"), msg, "ok", cx);
            }
            Err(err) => {
                self.set_notice(
                    t("启动到托盘"),
                    format!("{}: {err}", t("保存偏好失败")),
                    "failed",
                    cx,
                );
            }
        }
    }

    pub fn refresh_current(&mut self, cx: &mut Context<Self>) {
        match self.route {
            Route::PluginCenter => {
                self.refresh_provider_plugins_remote(true, cx);
            }
            Route::Overview => {
                if self.active_tool == "codex" {
                    self.refresh_overview(true, cx);
                } else if !self.active_tool.is_empty() {
                    self.refresh_standard_plugin_workspace(cx);
                    self.set_notice(t("健康检查"), t("已刷新当前插件工作区状态。"), "ok", cx);
                } else {
                    self.refresh_provider_plugins_remote(true, cx);
                }
            }
            Route::RelayEnvironment => self.refresh_relay_environment(true, cx),
            Route::GeminiAccounts => self.refresh_all_standard_plugin_quotas(cx),
            Route::GeminiEnhance => self.refresh_standard_plugin_workspace(cx),
            Route::GeminiMcp => self.refresh_standard_mcp(cx),
            Route::GeminiSkills => self.refresh_standard_skills(true, cx),
            Route::Lamplighter => self.refresh_lamplighter_remote(cx),
            Route::OfficialAccounts => self.refresh_official_accounts(true, cx),
            Route::Relay => self.refresh_relay_page(true, cx),
            Route::MultiLaunch => {
                self.refresh_settings_silent(cx);
                self.refresh_official_accounts(false, cx);
                self.refresh_multi_instances(true, cx);
            }
            Route::Context => self.refresh_mcp_page(true, cx),
            Route::Skills => self.refresh_skills_remote(cx),
            Route::Sessions => self.refresh_sessions(false, true, cx),
            Route::Enhance => {
                self.network_proxy_snapshot = commands::load_network_proxies().payload;
                self.refresh_enhance_page(cx);
            }
            Route::UserScripts => self.refresh_user_scripts_page(true, cx),
            Route::PluginMarket => self.load_plugin_market(self.plugin_source, true, cx),
            Route::AgentCache => self.scan_agent_cache_now(cx),
            Route::Maintenance => self.refresh_maintenance_page(true, cx),
            Route::About => self.refresh_about_page(true, cx),
            Route::Settings => {
                self.refresh_settings_silent(cx);
                self.watcher_state = Some(commands::load_watcher_state().payload);
                self.network_proxy_snapshot = commands::load_network_proxies().payload;
                self.official_snapshot = Some(commands::load_official_accounts().payload);
                cx.notify();
            }
        }
    }

    pub fn refresh_overview(&mut self, show_toast: bool, cx: &mut Context<Self>) {
        let tools_res = commands::list_tools();
        self.tool_entries = tools_res.payload.tools;
        self.spawn_tokio(
            cx,
            async move { commands::load_overview().await },
            move |store, result, cx| {
                store.overview = Some(result.payload);
                if show_toast {
                    store.set_notice(t("健康检查"), result.message, &result.status, cx);
                } else {
                    cx.notify();
                }
            },
        );
    }

    pub fn refresh_relay_environment(&mut self, show_toast: bool, cx: &mut Context<Self>) {
        self.env_refreshing = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { tokio::task::spawn_blocking(commands::check_relay_environment).await },
            move |store, join_res, cx| {
                store.env_refreshing = false;
                if let Ok(result) = join_res {
                    store.relay_environment = Some(result.payload);
                    if show_toast {
                        store.set_notice(
                            t("中转站环境配置检测"),
                            result.message,
                            &result.status,
                            cx,
                        );
                    }
                }
                cx.notify();
            },
        );
    }

    pub fn launch_codex(&mut self, cx: &mut Context<Self>) {
        if self.launch_pending {
            return;
        }
        self.launch_pending = true;
        let app_path = self.settings.codex_app_path.clone();
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                let req = LaunchRequest {
                    app_path,
                    debug_port: 9229,
                    helper_port: swivox_core::protocol_proxy::protocol_proxy_port(),
                    sync_active_relay: true,
                };
                let launch_res = commands::launch_swivox(req).await;
                let overview_res = commands::load_overview().await;
                (launch_res, overview_res)
            },
            |store, (launch_res, overview_res), cx| {
                store.launch_pending = false;
                store.overview = Some(overview_res.payload);
                store.set_notice(t("启动 Codex"), launch_res.message, &launch_res.status, cx);
            },
        );
    }

    pub fn restart_codex(&mut self, cx: &mut Context<Self>) {
        if self.launch_pending {
            return;
        }
        self.launch_pending = true;
        let app_path = self.settings.codex_app_path.clone();
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                let req = LaunchRequest {
                    app_path,
                    debug_port: 9229,
                    helper_port: swivox_core::protocol_proxy::protocol_proxy_port(),
                    sync_active_relay: true,
                };
                let restart_res = commands::restart_swivox(req).await;
                let overview_res = commands::load_overview().await;
                (restart_res, overview_res)
            },
            |store, (restart_res, overview_res), cx| {
                store.launch_pending = false;
                store.overview = Some(overview_res.payload);
                store.set_notice(t("重启 Codex"), restart_res.message, &restart_res.status, cx);
            },
        );
    }

    pub fn stop_codex(&mut self, cx: &mut Context<Self>) {
        if self.launch_pending {
            return;
        }
        self.launch_pending = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                let stop_res = commands::stop_swivox(None).await;
                let overview_res = commands::load_overview().await;
                (stop_res, overview_res)
            },
            |store, (stop_res, overview_res), cx| {
                store.launch_pending = false;
                store.overview = Some(overview_res.payload);
                store.set_notice(t("停止 Codex"), stop_res.message, &stop_res.status, cx);
            },
        );
    }

    // ========================================================================
    // 官方账号管理动作
    // ========================================================================

    pub fn open_external_url(&mut self, url: String, cx: &mut Context<Self>) {
        let res = commands::open_external_url(url);
        if res.status != "ok" {
            self.set_notice(t("打开浏览器"), res.message, &res.status, cx);
        }
    }

    pub fn refresh_official_accounts(&mut self, show_toast: bool, cx: &mut Context<Self>) {
        self.official_loading = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { tokio::task::spawn_blocking(commands::load_official_accounts).await },
            move |store, join_res, cx| {
                store.official_loading = false;
                if let Ok(res) = join_res {
                    store.official_snapshot = Some(res.payload);
                    if show_toast {
                        store.set_notice(t("官方账号"), res.message, &res.status, cx);
                    }
                }
                cx.notify();
            },
        );
    }

    pub fn start_official_oauth(&mut self, label: Option<String>, cx: &mut Context<Self>) {
        if self.oauth_waiting {
            return;
        }
        self.oauth_waiting = true;
        self.oauth_reauth_target = None;
        cx.notify();

        self.spawn_tokio(
            cx,
            async move { commands::start_official_oauth_login().await },
            move |store, start_res, cx| {
                if start_res.status != "ok" || start_res.payload.is_none() {
                    store.oauth_waiting = false;
                    store.set_notice(t("OAuth 登录"), start_res.message, "failed", cx);
                    return;
                }
                let session = start_res.payload.unwrap();
                let _ = commands::open_external_url(session.auth_url.clone());
                let login_id = session.login_id.clone();
                store.oauth_session = Some(session);
                cx.notify();

                store.spawn_tokio(
                    cx,
                    async move {
                        commands::complete_official_oauth_login(CompleteOfficialOAuthRequest {
                            login_id,
                            label,
                            set_active: true,
                            expected_email: None,
                        })
                        .await
                    },
                    |store, complete_res, cx| {
                        store.oauth_waiting = false;
                        if complete_res.status == "ok" {
                            store.oauth_session = None;
                            store.oauth_reauth_target = None;
                            store.official_snapshot = Some(complete_res.payload);
                            store.refresh_settings_silent(cx);
                            store.reload_lamplighter_local(cx);
                            store.set_notice(t("官方账号"), complete_res.message, "ok", cx);
                        } else {
                            cx.notify();
                        }
                    },
                );
            },
        );
    }

    pub fn start_official_reauth(
        &mut self,
        account: OfficialAccountView,
        cx: &mut Context<Self>,
    ) {
        if self.oauth_waiting {
            return;
        }
        let target_id = account.id.clone();
        let target_email = account.email.clone();
        let expected_email = target_email.clone();
        self.oauth_waiting = true;
        self.oauth_reauth_target = Some((target_id.clone(), target_email));
        cx.notify();

        self.spawn_tokio(
            cx,
            async move { commands::start_official_oauth_login_for(Some(target_id)).await },
            move |store, start_res, cx| {
                if start_res.status != "ok" || start_res.payload.is_none() {
                    store.oauth_waiting = false;
                    store.oauth_reauth_target = None;
                    store.set_notice(t("重新授权"), start_res.message, "failed", cx);
                    return;
                }
                let session = start_res.payload.unwrap();
                let _ = commands::open_external_url(session.auth_url.clone());
                let login_id = session.login_id.clone();
                store.oauth_session = Some(session);
                cx.notify();

                store.spawn_tokio(
                    cx,
                    async move {
                        commands::complete_official_oauth_login(CompleteOfficialOAuthRequest {
                            login_id,
                            label: None,
                            set_active: false,
                            expected_email: Some(expected_email),
                        })
                        .await
                    },
                    |store, complete_res, cx| {
                        store.oauth_waiting = false;
                        if complete_res.status == "ok" {
                            store.oauth_session = None;
                            store.oauth_reauth_target = None;
                            store.official_snapshot = Some(complete_res.payload);
                            store.refresh_settings_silent(cx);
                            store.reload_lamplighter_local(cx);
                            store.set_notice(t("重新授权"), complete_res.message, "ok", cx);
                        } else {
                            cx.notify();
                        }
                    },
                );
            },
        );
    }

    pub fn submit_manual_oauth_callback(
        &mut self,
        callback_url: String,
        label: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let trimmed = callback_url.trim().to_string();
        if trimmed.is_empty() {
            self.set_notice(
                t("手动回调验证"),
                t("请粘贴浏览器回调 URL 或授权 code"),
                "failed",
                cx,
            );
            return;
        }
        let reauth_email = self.oauth_reauth_target.as_ref().map(|(_, e)| e.clone());
        let is_reauth = reauth_email.is_some();
        self.spawn_tokio(
            cx,
            async move {
                commands::submit_official_oauth_callback(SubmitOfficialOAuthCallbackRequest {
                    callback_url: trimmed,
                    label: if is_reauth { None } else { label },
                    set_active: !is_reauth,
                    expected_email: reauth_email,
                })
                .await
            },
            |store, res, cx| {
                if res.status == "ok" {
                    store.oauth_session = None;
                    store.oauth_waiting = false;
                    store.oauth_reauth_target = None;
                    store.official_snapshot = Some(res.payload);
                    store.refresh_settings_silent(cx);
                    store.reload_lamplighter_local(cx);
                    store.set_notice(t("官方账号"), res.message, "ok", cx);
                } else {
                    store.set_notice(t("手动回调验证"), res.message, "failed", cx);
                }
            },
        );
    }

    pub fn cancel_official_oauth(&mut self, cx: &mut Context<Self>) {
        let _ = commands::cancel_official_oauth_login();
        self.oauth_session = None;
        self.oauth_waiting = false;
        self.oauth_reauth_target = None;
        cx.notify();
    }

    pub fn import_official_from_local(&mut self, cx: &mut Context<Self>) {
        if self.importing_official {
            return;
        }
        self.importing_official = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::import_official_account_from_local(None).await },
            |store, res, cx| {
                store.importing_official = false;
                store.official_snapshot = Some(res.payload);
                store.set_notice(t("导入本机账号"), res.message, &res.status, cx);
            },
        );
    }

    pub fn import_official_from_text(
        &mut self,
        input: String,
        label: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let trimmed = input.trim().to_string();
        if trimmed.is_empty() {
            self.set_notice(
                t("导入官方账号"),
                t("请粘贴 JSON、auth.json 内容或 Refresh Token"),
                "failed",
                cx,
            );
            return;
        }
        if self.importing_official {
            return;
        }
        self.importing_official = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                commands::import_official_accounts(ImportOfficialAccountsRequest {
                    input: trimmed,
                    label,
                })
                .await
            },
            |store, res, cx| {
                store.importing_official = false;
                store.official_snapshot = Some(res.payload);
                if res.status == "ok" {
                    store.import_open = false;
                }
                store.set_notice(t("导入官方账号"), res.message, &res.status, cx);
            },
        );
    }

    pub fn open_official_export_modal(&mut self, cx: &mut Context<Self>) {
        let all_ids: HashSet<String> = self
            .official_snapshot
            .as_ref()
            .map(|s| s.accounts.iter().map(|a| a.id.clone()).collect())
            .unwrap_or_default();
        if all_ids.is_empty() {
            self.set_notice(t("导出官方账号"), t("暂无可导出的官方账号。"), "failed", cx);
            return;
        }
        self.official_export_selected_ids = all_ids;
        self.official_export_modal_open = true;
        self.official_export_saving = false;
        cx.notify();
    }

    fn selected_official_ids_in_order(&self) -> Vec<String> {
        self.official_snapshot
            .as_ref()
            .map(|s| {
                s.accounts
                    .iter()
                    .filter(|a| self.official_export_selected_ids.contains(&a.id))
                    .map(|a| a.id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn copy_selected_official_accounts(&mut self, cx: &mut Context<Self>) {
        let ids = self.selected_official_ids_in_order();
        if ids.is_empty() {
            self.set_notice(t("导出官方账号"), t("请至少选择一个要导出的账号。"), "failed", cx);
            return;
        }
        let count = ids.len();
        let res = commands::export_official_accounts(Some(ids));
        if res.status == "ok" {
            self.official_export_modal_open = false;
            cx.write_to_clipboard(ClipboardItem::new_string(res.payload));
            self.set_notice(
                t("导出官方账号"),
                swivox_backend::i18n::tf(
                    "已复制 {0} 个官方账号 JSON 到剪贴板。",
                    &[&count.to_string()],
                ),
                "ok",
                cx,
            );
        } else {
            self.set_notice(t("导出官方账号"), res.message, "failed", cx);
        }
    }

    pub fn export_selected_official_accounts_to_file(&mut self, cx: &mut Context<Self>) {
        if self.official_export_saving {
            return;
        }
        let ids = self.selected_official_ids_in_order();
        if ids.is_empty() {
            self.set_notice(t("导出官方账号"), t("请至少选择一个要导出的账号。"), "failed", cx);
            return;
        }
        let count = ids.len();
        let res = commands::export_official_accounts(Some(ids));
        if res.status != "ok" {
            self.set_notice(t("导出官方账号"), res.message, "failed", cx);
            return;
        }
        let json_payload = res.payload;
        let default_name = format!(
            "swivox-codex-accounts-{}.json",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        );
        self.official_export_saving = true;
        cx.notify();

        cx.spawn(async move |weak, cx| {
            let dialog_res = rfd::AsyncFileDialog::new()
                .set_title(t("导出 Codex 官方账号"))
                .set_file_name(default_name)
                .add_filter("JSON", &["json"])
                .save_file()
                .await;
            let _ = weak.update(cx, |store, cx| {
                store.official_export_saving = false;
                if let Some(handle) = dialog_res {
                    let path = handle.path().to_path_buf();
                    match swivox_core::settings::atomic_write_private(&path, json_payload.as_bytes()) {
                        Ok(()) => {
                            store.official_export_modal_open = false;
                            let path_str = path.to_string_lossy().to_string();
                            store.set_notice(
                                t("导出官方账号"),
                                swivox_backend::i18n::tf(
                                    "已将 {0} 个官方账号导出到文件：{1}",
                                    &[&count.to_string(), &path_str],
                                ),
                                "ok",
                                cx,
                            );
                        }
                        Err(err) => {
                            store.set_notice(
                                t("导出官方账号"),
                                format!("{}：{err}", t("写入导出文件失败")),
                                "failed",
                                cx,
                            );
                        }
                    }
                } else {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn switch_official_account(
        &mut self,
        account_id: String,
        restart_codex: bool,
        cx: &mut Context<Self>,
    ) {
        self.switching_account_id = Some(account_id.clone());
        self.use_confirm_account = None;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                let switch_res =
                    commands::switch_official_account(account_id, Some(restart_codex)).await;
                let overview_res = commands::load_overview().await;
                (switch_res, overview_res)
            },
            |store, (res, overview_res), cx| {
                store.switching_account_id = None;
                store.overview = Some(overview_res.payload);
                if res.status == "ok" {
                    if let Some(payload) = res.payload {
                        store.official_snapshot = Some(payload.accounts);
                        store.settings = payload.settings;
                    } else {
                        store.refresh_settings_silent(cx);
                    }
                    store.set_notice(t("切换官方账号"), res.message, "ok", cx);
                } else {
                    store.set_notice(t("切换官方账号"), res.message, "failed", cx);
                }
            },
        );
    }

    pub fn bind_relay_for_account(
        &mut self,
        account: OfficialAccountView,
        next_relay_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.open_binding_dropdown_for = None;
        let is_active = account.is_active;
        let acc_id = account.id.clone();
        let req = UpdateOfficialAccountRequest {
            account_id: account.id,
            label: account.label,
            bound_relay_profile_id: next_relay_id.filter(|s| !s.trim().is_empty()),
            proxy_mode: Some(account.proxy_mode),
            egress_proxy_url: account.egress_proxy_url,
        };
        let res = commands::update_official_account(req);
        self.official_snapshot = Some(res.payload);
        if res.status == "ok" {
            if is_active {
                self.switch_official_account(acc_id, false, cx);
            } else {
                self.set_notice(
                    t("绑定供应商"),
                    t("已保存该官方账号绑定的供应商。"),
                    "ok",
                    cx,
                );
            }
        } else {
            self.set_notice(t("绑定供应商"), res.message, "failed", cx);
        }
    }

    pub fn save_official_account_meta(
        &mut self,
        account: OfficialAccountView,
        next_label: String,
        proxy_mode: String,
        proxy_url: String,
        cx: &mut Context<Self>,
    ) {
        let trimmed = next_label.trim().to_string();
        let trimmed_proxy = proxy_url.trim().to_string();
        let req = UpdateOfficialAccountRequest {
            account_id: account.id,
            label: (!trimmed.is_empty()).then_some(trimmed),
            bound_relay_profile_id: account.bound_relay_profile_id,
            proxy_mode: Some(proxy_mode),
            egress_proxy_url: (!trimmed_proxy.is_empty()).then_some(trimmed_proxy),
        };
        let res = commands::update_official_account(req);
        self.official_snapshot = Some(res.payload);
        if res.status == "ok" {
            self.editing_account_id = None;
            self.reload_lamplighter_local(cx);
            self.set_notice(t("账号设置"), t("已更新官方账号备注与代理设置。"), "ok", cx);
        } else {
            self.set_notice(t("账号设置"), res.message, "failed", cx);
        }
    }

    pub fn refresh_official_quota(&mut self, account_id: Option<String>, cx: &mut Context<Self>) {
        if self.refreshing_quota_id.is_some() {
            return;
        }
        self.refreshing_quota_id = Some(
            account_id
                .clone()
                .unwrap_or_else(|| "__all__".to_string()),
        );
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::refresh_official_account_quota(account_id).await },
            |store, res, cx| {
                store.refreshing_quota_id = None;
                store.official_snapshot = Some(res.payload);
                store.set_notice(t("刷新配额"), res.message, &res.status, cx);
            },
        );
    }

    pub fn delete_official_account(
        &mut self,
        account: OfficialAccountView,
        cx: &mut Context<Self>,
    ) {
        self.delete_confirm_account = None;
        let res = commands::delete_official_account(account.id);
        let empty = res.payload.accounts.is_empty();
        self.official_snapshot = Some(res.payload);
        if empty {
            self.official_page = 1;
        }
        self.refresh_settings_silent(cx);
        self.set_notice(t("删除官方账号"), res.message, &res.status, cx);
    }

    // ========================================================================
    // Codex 多开管理动作
    // ========================================================================

    pub fn refresh_multi_instances(&mut self, show_error_toast: bool, cx: &mut Context<Self>) {
        if self.multi_instances_loading {
            return;
        }
        self.multi_instances_loading = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::list_codex_multi_instances().await },
            move |store, res, cx| {
                store.multi_instances_loading = false;
                store.multi_instances = res
                    .payload
                    .instances
                    .into_iter()
                    .filter(should_display_multi_instance)
                    .collect();
                if show_error_toast && res.status != "ok" {
                    store.set_notice(t("当前运行实例"), res.message, &res.status, cx);
                } else {
                    cx.notify();
                }
            },
        );
    }

    pub fn launch_multi_profile(&mut self, profile_id: String, cx: &mut Context<Self>) {
        if self.multi_launch_pending.is_some() {
            return;
        }
        self.multi_launch_pending = Some(profile_id.clone());
        cx.notify();

        let instance_id = profile_id.clone();
        self.spawn_tokio(
            cx,
            async move {
                let launch_res = commands::launch_codex_multi_instance(CodexMultiLaunchRequest {
                    settings: None,
                    profile_id,
                    instance_id: String::new(),
                    app_path: String::new(),
                    debug_port: 0,
                })
                .await;
                let (outcome, latest) = poll_multi_instance_in_tokio(&instance_id).await;
                (launch_res, outcome, latest)
            },
            |store, (launch_res, outcome, latest), cx| {
                store.multi_launch_pending = None;
                store.multi_instances = latest;
                match outcome {
                    MultiPollOutcome::Ready => {
                        store.set_notice(
                            t("Codex多开"),
                            t("Codex 多开实例已就绪。"),
                            "ok",
                            cx,
                        );
                    }
                    MultiPollOutcome::Failed => {
                        store.set_notice(
                            t("Codex多开"),
                            t("Codex 实例启动失败，请查看实例列表中的原因。"),
                            "failed",
                            cx,
                        );
                    }
                    MultiPollOutcome::Pending => {
                        store.set_notice(t("Codex多开"), launch_res.message, &launch_res.status, cx);
                    }
                }
            },
        );
    }

    pub fn launch_multi_official_account(
        &mut self,
        account_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.multi_launch_pending.is_some() {
            return;
        }
        let profile_key = format!("official:{account_id}");
        let instance_key = format!("official-{account_id}");
        self.multi_launch_pending = Some(profile_key.clone());
        cx.notify();

        self.spawn_tokio(
            cx,
            async move {
                let launch_res = commands::launch_codex_multi_instance(CodexMultiLaunchRequest {
                    settings: None,
                    profile_id: profile_key,
                    instance_id: instance_key.clone(),
                    app_path: String::new(),
                    debug_port: 0,
                })
                .await;
                let (outcome, latest) = poll_multi_instance_in_tokio(&instance_key).await;
                (launch_res, outcome, latest)
            },
            |store, (launch_res, outcome, latest), cx| {
                store.multi_launch_pending = None;
                store.multi_instances = latest;
                match outcome {
                    MultiPollOutcome::Ready => {
                        store.set_notice(
                            t("Codex多开"),
                            t("官方账号多开实例已就绪。"),
                            "ok",
                            cx,
                        );
                    }
                    MultiPollOutcome::Failed => {
                        store.set_notice(
                            t("Codex多开"),
                            t("Codex 实例启动失败，请查看实例列表中的原因。"),
                            "failed",
                            cx,
                        );
                    }
                    MultiPollOutcome::Pending => {
                        store.set_notice(t("Codex多开"), launch_res.message, &launch_res.status, cx);
                    }
                }
            },
        );
    }

    pub fn restart_multi_instance(&mut self, instance_id: String, cx: &mut Context<Self>) {
        if self.multi_action_pending.is_some() {
            return;
        }
        self.multi_action_pending = Some(instance_id.clone());
        cx.notify();

        self.spawn_tokio(
            cx,
            async move {
                let res = commands::restart_codex_multi_instance(CodexMultiInstanceRequest {
                    instance_id,
                })
                .await;
                let list_res = commands::list_codex_multi_instances().await;
                (res, list_res)
            },
            |store, (res, list_res), cx| {
                store.multi_action_pending = None;
                store.multi_instances = list_res
                    .payload
                    .instances
                    .into_iter()
                    .filter(should_display_multi_instance)
                    .collect();
                store.set_notice(t("重启 Codex 实例"), res.message, &res.status, cx);
            },
        );
    }

    pub fn stop_multi_instance(&mut self, instance_id: String, cx: &mut Context<Self>) {
        if self.multi_action_pending.is_some() {
            return;
        }
        self.multi_action_pending = Some(instance_id.clone());
        cx.notify();

        self.spawn_tokio(
            cx,
            async move {
                let res = commands::stop_codex_multi_instance(CodexMultiInstanceRequest {
                    instance_id,
                })
                .await;
                let list_res = commands::list_codex_multi_instances().await;
                (res, list_res)
            },
            |store, (res, list_res), cx| {
                store.multi_action_pending = None;
                store.multi_instances = list_res
                    .payload
                    .instances
                    .into_iter()
                    .filter(should_display_multi_instance)
                    .collect();
                store.set_notice(t("结束 Codex 实例"), res.message, &res.status, cx);
            },
        );
    }

    // ========================================================================
    // 供应商切换与 Profile 详情编辑动作 (Phase 3)
    // ========================================================================

    pub fn refresh_relay_page(&mut self, show_toast: bool, cx: &mut Context<Self>) {
        self.refresh_settings_silent(cx);
        self.official_snapshot = Some(commands::load_official_accounts().payload);
        self.env_conflicts = commands::check_env_conflicts().payload.conflicts;
        self.pending_provider_import = commands::load_pending_provider_import().payload.pending;
        let files_res = commands::read_relay_files();
        if files_res.status == "ok" {
            self.relay_files = Some(files_res.payload);
        }
        if show_toast {
            self.set_notice(t("供应商列表"), t("已同步最新供应商配置状态。"), "ok", cx);
        } else {
            cx.notify();
        }
    }

    pub fn set_relay_master_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings.relay_profiles_enabled = enabled;
        let saved = commands::save_settings(self.settings.clone());
        if saved.status == "ok" {
            self.settings = saved.payload.settings;
            let msg = if enabled {
                t("已开启供应商配置切换。")
            } else {
                t("已关闭供应商配置切换（仅保存设置，不再改写 Codex live 文件）。")
            };
            self.set_notice(t("启用供应商配置切换"), msg, "ok", cx);
        } else {
            self.set_notice(t("启用供应商配置切换"), saved.message, "failed", cx);
        }
    }

    pub fn remove_all_env_conflicts(&mut self, cx: &mut Context<Self>) {
        let names: Vec<String> = self
            .env_conflicts
            .iter()
            .map(|c| c.name.clone())
            .collect();
        if names.is_empty() {
            return;
        }
        let res = commands::remove_env_conflicts(RemoveEnvConflictsRequest { names });
        self.env_conflicts = res.payload.remaining;
        self.set_notice(t("环境变量冲突"), res.message, &res.status, cx);
    }

    pub fn toggle_ccs_import(&mut self, cx: &mut Context<Self>) {
        self.ccs_import_open = !self.ccs_import_open;
        if self.ccs_import_open {
            let res = commands::load_ccs_providers();
            self.ccs_providers = Some(res.payload);
        }
        cx.notify();
    }

    pub fn refresh_ccs_providers(&mut self, cx: &mut Context<Self>) {
        let res = commands::load_ccs_providers();
        let status = res.status.clone();
        let msg = res.message.clone();
        self.ccs_providers = Some(res.payload);
        self.set_notice("cc-switch", msg, &status, cx);
    }

    pub fn save_ccs_db_path(&mut self, next_path: String, cx: &mut Context<Self>) {
        self.settings.ccs_db_path = next_path.trim().to_string();
        let saved = commands::save_settings(self.settings.clone());
        if saved.status == "ok" {
            self.settings = saved.payload.settings;
            let res = commands::load_ccs_providers();
            let status = res.status.clone();
            let msg = res.message.clone();
            self.ccs_providers = Some(res.payload);
            self.set_notice("cc-switch", msg, &status, cx);
        } else {
            self.set_notice("cc-switch", saved.message, "failed", cx);
        }
    }

    pub fn import_ccs_providers_now(&mut self, cx: &mut Context<Self>) {
        let res = commands::import_ccs_providers();
        if res.status == "ok" {
            self.settings = res.payload.settings;
            self.ccs_import_open = false;
            self.tool_entries = commands::list_tools().payload.tools;
            self.set_notice(t("从第三方导入"), res.message, "ok", cx);
        } else {
            self.set_notice(t("从第三方导入"), res.message, "failed", cx);
        }
    }

    pub fn confirm_pending_url_import(&mut self, cx: &mut Context<Self>) {
        let res = commands::confirm_pending_provider_import();
        self.pending_provider_import = None;
        if res.status == "ok" {
            self.settings = res.payload.settings;
            self.tool_entries = commands::list_tools().payload.tools;
            self.set_notice(t("导入供应商"), res.message, "ok", cx);
        } else {
            self.set_notice(t("导入供应商"), res.message, "failed", cx);
        }
    }

    pub fn dismiss_pending_url_import(&mut self, cx: &mut Context<Self>) {
        let _ = commands::dismiss_pending_provider_import();
        self.pending_provider_import = None;
        cx.notify();
    }

    pub fn open_relay_catalog(&mut self, cx: &mut Context<Self>) {
        self.relay_catalog_query.clear();
        self.relay_subscreen = RelaySubscreen::Catalog;
        self.doctor_result = None;
        cx.notify();
    }

    pub fn back_to_relay_list(&mut self, cx: &mut Context<Self>) {
        self.relay_subscreen = RelaySubscreen::List;
        self.doctor_result = None;
        cx.notify();
    }

    fn seed_editor(
        &mut self,
        profile: RelayProfile,
        aggregate: Option<AggregateRelayProfile>,
        is_new: bool,
        cx: &mut Context<Self>,
    ) {
        self.relay_editor_seq = self.relay_editor_seq.wrapping_add(1);
        let id = profile.id.clone();
        self.relay_editor_seed = Some(RelayEditorSeed {
            seq: self.relay_editor_seq,
            profile,
            aggregate,
            is_new,
        });
        self.doctor_result = None;
        self.relay_subscreen = RelaySubscreen::Editor {
            profile_id: id,
            is_new,
        };
        let files_res = commands::read_relay_files();
        if files_res.status == "ok" {
            self.relay_files = Some(files_res.payload);
        }
        cx.notify();
    }

    pub fn open_new_custom_relay(&mut self, cx: &mut Context<Self>) {
        let draft = create_custom_relay_profile(&self.settings);
        self.seed_editor(draft, None, true, cx);
    }

    pub fn open_new_preset_relay(&mut self, preset_index: usize, cx: &mut Context<Self>) {
        let Some(preset) = PROVIDER_PRESETS.get(preset_index) else {
            return;
        };
        let draft = create_preset_relay_profile(&self.settings, preset);
        self.seed_editor(draft, None, true, cx);
    }

    pub fn open_new_aggregate_relay(&mut self, model_aggregation: bool, cx: &mut Context<Self>) {
        let (profile, agg) = create_aggregate_draft(&self.settings, model_aggregation);
        self.seed_editor(profile, Some(agg), true, cx);
    }

    pub fn open_edit_relay(&mut self, profile_id: String, cx: &mut Context<Self>) {
        let Some(mut profile) = self
            .settings
            .relay_profiles
            .iter()
            .find(|p| p.id == profile_id)
            .cloned()
        else {
            return;
        };
        let agg = self
            .settings
            .aggregate_relay_profiles
            .iter()
            .find(|a| a.id == profile_id)
            .cloned();

        // 若正在编辑当前生效的非聚合供应商，优先同步 live config.toml 内容以便预览一致
        if profile.id == self.settings.active_relay_id && profile.relay_mode != RelayMode::Aggregate
        {
            let files_res = commands::read_relay_files();
            if files_res.status == "ok" {
                if !files_res.payload.config_contents.trim().is_empty() {
                    profile.config_contents = files_res.payload.config_contents.clone();
                }
                self.relay_files = Some(files_res.payload);
            }
        }
        self.seed_editor(profile, agg, false, cx);
    }

    pub fn move_relay_profile(
        &mut self,
        profile_id: String,
        move_up: bool,
        cx: &mut Context<Self>,
    ) {
        let mut next = self.settings.clone();
        if !move_relay_profile_in_view(&mut next, &profile_id, move_up, self.relay_view_tab) {
            return;
        }
        let saved = commands::save_settings(next);
        if saved.status == "ok" {
            self.settings = saved.payload.settings;
            cx.notify();
        }
    }

    pub fn duplicate_relay(&mut self, profile_id: String, cx: &mut Context<Self>) {
        let mut next = self.settings.clone();
        if duplicate_relay_profile(&mut next, &profile_id).is_none() {
            return;
        }
        let saved = commands::save_settings(next);
        if saved.status == "ok" {
            self.settings = saved.payload.settings;
            self.tool_entries = commands::list_tools().payload.tools;
            self.set_notice(t("复制"), t("已创建供应商配置副本。"), "ok", cx);
        } else {
            self.set_notice(t("复制"), saved.message, "failed", cx);
        }
    }

    pub fn delete_relay(&mut self, profile_id: String, cx: &mut Context<Self>) {
        self.delete_confirm_relay_id = None;
        let mut next = self.settings.clone();
        if !remove_relay_profile(&mut next, &profile_id) {
            self.set_notice(
                t("删除供应商"),
                t("至少需要保留一个供应商配置。"),
                "failed",
                cx,
            );
            return;
        }
        let saved = commands::save_settings(next);
        if saved.status == "ok" {
            self.settings = saved.payload.settings;
            self.tool_entries = commands::list_tools().payload.tools;
            self.set_notice(t("删除供应商"), t("供应商已删除。"), "ok", cx);
        } else {
            self.set_notice(t("删除供应商"), saved.message, "failed", cx);
        }
    }

    pub fn switch_relay_profile(
        &mut self,
        target_id: String,
        restart_codex: bool,
        cx: &mut Context<Self>,
    ) {
        if self.relay_switching {
            return;
        }
        self.use_confirm_relay_id = None;
        self.relay_switching = true;

        let prev_id = self.settings.active_relay_id.clone();
        let mut next_settings = self.settings.clone();
        next_settings.relay_profiles_enabled = true;
        next_settings.active_relay_id = target_id;
        let app_path = next_settings.codex_app_path.clone();
        cx.notify();

        self.spawn_tokio(
            cx,
            async move {
                let switch_res = tokio::task::spawn_blocking(move || {
                    commands::switch_relay_profile(RelayProfileSwitchRequest {
                        settings: next_settings,
                        previous_active_relay_id: prev_id,
                    })
                })
                .await;

                if restart_codex
                    && let Ok(ref res) = switch_res
                    && res.status == "ok"
                {
                    let _ = commands::restart_swivox(LaunchRequest {
                        app_path,
                        debug_port: 9229,
                        helper_port: swivox_core::protocol_proxy::protocol_proxy_port(),
                        sync_active_relay: true,
                    })
                    .await;
                }
                let overview_res = commands::load_overview().await;
                (switch_res, overview_res)
            },
            |store, (join_res, overview_res), cx| {
                store.relay_switching = false;
                store.overview = Some(overview_res.payload);
                store.official_snapshot = Some(commands::load_official_accounts().payload);
                let files_res = commands::read_relay_files();
                if files_res.status == "ok" {
                    store.relay_files = Some(files_res.payload);
                }
                if let Ok(res) = join_res {
                    if res.status == "ok" {
                        store.settings = res.payload.settings;
                    }
                    store.set_notice(t("切换供应商配置"), res.message, &res.status, cx);
                } else {
                    store.set_notice(
                        t("切换供应商配置"),
                        t("后台供应商切换任务异常中断"),
                        "failed",
                        cx,
                    );
                }
            },
        );
    }

    pub fn save_edited_relay_profile(
        &mut self,
        draft: RelayProfile,
        aggregate: Option<AggregateRelayProfile>,
        is_new: bool,
        switch_after_save: bool,
        cx: &mut Context<Self>,
    ) {
        let mut next_settings = self.settings.clone();
        let target_id = draft.id.clone();
        upsert_relay_profile_into_settings(&mut next_settings, draft, aggregate.clone());

        let agg_map: std::collections::HashMap<String, AggregateRelayProfile> = next_settings
            .aggregate_relay_profiles
            .iter()
            .map(|a| (a.id.clone(), a.clone()))
            .collect();
        if let Some(saved_p) = next_settings
            .relay_profiles
            .iter()
            .find(|p| p.id == target_id)
        {
            self.relay_view_tab = relay_provider_view(saved_p, &agg_map);
        }

        let saved = commands::save_settings(next_settings);
        if saved.status != "ok" {
            self.set_notice(t("保存供应商"), saved.message, "failed", cx);
            return;
        }
        self.settings = saved.payload.settings;
        self.tool_entries = commands::list_tools().payload.tools;

        let should_apply_live = switch_after_save
            || (!is_new
                && self.settings.active_relay_id == target_id
                && self.settings.relay_profiles_enabled);

        self.relay_subscreen = RelaySubscreen::List;
        self.doctor_result = None;

        if should_apply_live {
            self.switch_relay_profile(target_id, false, cx);
        } else {
            self.set_notice(t("保存供应商"), t("供应商配置已保存。"), "ok", cx);
        }
    }

    pub fn test_relay_profile(&mut self, profile: RelayProfile, cx: &mut Context<Self>) {
        if self.testing_profile_id.is_some() {
            return;
        }
        self.testing_profile_id = Some(profile.id.clone());
        let name = if profile.name.trim().is_empty() {
            t("未命名供应商")
        } else {
            profile.name.clone()
        };
        cx.notify();

        self.spawn_tokio(
            cx,
            async move { commands::test_relay_profile(profile).await },
            move |store, res, cx| {
                store.testing_profile_id = None;
                store.set_notice(
                    format!("{} ({name})", t("发送 hi 测试")),
                    res.message,
                    &res.status,
                    cx,
                );
            },
        );
    }

    pub fn diagnose_relay_profile(&mut self, profile: RelayProfile, cx: &mut Context<Self>) {
        if self.doctor_running {
            return;
        }
        self.doctor_running = true;
        self.doctor_result = None;
        cx.notify();

        self.spawn_tokio(
            cx,
            async move { commands::diagnose_relay_profile(profile).await },
            |store, res, cx| {
                store.doctor_running = false;
                store.doctor_result = Some(res.payload);
                if res.status != "ok" {
                    store.set_notice(t("诊断供应商"), res.message, &res.status, cx);
                } else {
                    cx.notify();
                }
            },
        );
    }

    pub fn fetch_upstream_models(&mut self, profile: RelayProfile, cx: &mut Context<Self>) {
        if self.fetching_models {
            return;
        }
        self.fetching_models = true;
        cx.notify();

        self.spawn_tokio(
            cx,
            async move { commands::fetch_relay_profile_models(profile).await },
            |store, res, cx| {
                store.fetching_models = false;
                if res.status == "ok" {
                    store.fetched_models_seq = store.fetched_models_seq.wrapping_add(1);
                    store.last_fetched_models = Some((
                        store.fetched_models_seq,
                        res.payload.models,
                        res.payload.model_windows,
                    ));
                }
                store.set_notice(t("获取上游模型"), res.message, &res.status, cx);
            },
        );
    }

    pub fn bind_official_to_relay(
        &mut self,
        relay_profile_id: String,
        official_account_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let res = commands::bind_relay_official_account(BindRelayOfficialAccountRequest {
            relay_profile_id,
            official_account_id: official_account_id.filter(|s| !s.trim().is_empty()),
        });
        self.official_snapshot = Some(res.payload);
        let files_res = commands::read_relay_files();
        if files_res.status == "ok" {
            self.relay_files = Some(files_res.payload);
        }
        self.set_notice(t("绑定官方账号"), res.message, &res.status, cx);
    }

    pub fn save_live_config_file(&mut self, contents: String, cx: &mut Context<Self>) {
        let res = commands::save_relay_file(SaveRelayFileRequest {
            kind: "config".to_string(),
            contents,
        });
        let status = res.status.clone();
        let msg = res.message.clone();
        if status == "ok" {
            self.relay_files = Some(res.payload);
            self.refresh_settings_silent(cx);
        }
        self.set_notice("config.toml", msg, &status, cx);
    }

    // ========================================================================
    // Phase 4A：MCP 管理动作
    // ========================================================================

    pub fn refresh_mcp_page(&mut self, show_toast: bool, cx: &mut Context<Self>) {
        self.refresh_settings_silent(cx);
        let managed = commands::list_context_entries(ContextSettingsRequest {
            settings: self.settings.clone(),
        });
        self.mcp_entries = managed.payload.entries.mcp_servers;
        let live = commands::read_live_context_entries();
        self.mcp_live_entries = live.payload.entries.mcp_servers;
        if show_toast {
            self.set_notice("MCP", managed.message, &managed.status, cx);
        } else {
            cx.notify();
        }
    }

    pub fn open_mcp_editor(
        &mut self,
        id: String,
        toml_body: String,
        is_new: bool,
        cx: &mut Context<Self>,
    ) {
        self.mcp_editor_seq = self.mcp_editor_seq.wrapping_add(1);
        self.mcp_editor_seed = Some((self.mcp_editor_seq, id, toml_body, is_new));
        self.mcp_editor_open = true;
        self.mcp_import_open = false;
        cx.notify();
    }

    pub fn upsert_mcp_entry(&mut self, id: String, toml_body: String, cx: &mut Context<Self>) {
        let trimmed_id = id.trim().to_string();
        if trimmed_id.is_empty() {
            self.set_notice("MCP", t("请填写 MCP 服务器标识 (ID)。"), "failed", cx);
            return;
        }
        let res = commands::upsert_context_entry(ContextEntryRequest {
            settings: self.settings.clone(),
            kind: "mcp".to_string(),
            id: trimmed_id,
            toml_body,
        });
        if res.status != "ok" {
            self.set_notice("MCP", res.message, "failed", cx);
            return;
        }
        let saved = commands::save_settings(res.payload.settings);
        if saved.status == "ok" {
            self.settings = saved.payload.settings;
            self.mcp_entries = res.payload.entries.mcp_servers;
            let sync_res = commands::sync_live_context_entries(ContextSettingsRequest {
                settings: self.settings.clone(),
            });
            self.mcp_live_entries = sync_res.payload.entries.mcp_servers;
            self.mcp_editor_open = false;
            self.set_notice("MCP", t("MCP 服务器已保存并同步至 config.toml。"), "ok", cx);
        } else {
            self.set_notice("MCP", saved.message, "failed", cx);
        }
    }

    pub fn toggle_mcp_entry_enabled(
        &mut self,
        entry: CodexContextEntry,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let mut form = commands::parse_mcp_entry(entry.toml_body.clone())
            .payload
            .form;
        form.enabled = enabled;
        let built = commands::build_mcp_entry(form);
        if built.status != "ok" {
            self.set_notice("MCP", built.message, "failed", cx);
            return;
        }
        self.upsert_mcp_entry(entry.id, built.payload.toml_body, cx);
    }

    pub fn delete_mcp_entry(&mut self, id: String, cx: &mut Context<Self>) {
        let res = commands::delete_context_entry(ContextDeleteRequest {
            settings: self.settings.clone(),
            kind: "mcp".to_string(),
            id,
        });
        if res.status != "ok" {
            self.set_notice("MCP", res.message, "failed", cx);
            return;
        }
        let saved = commands::save_settings(res.payload.settings);
        if saved.status == "ok" {
            self.settings = saved.payload.settings;
            self.mcp_entries = res.payload.entries.mcp_servers;
            let sync_res = commands::sync_live_context_entries(ContextSettingsRequest {
                settings: self.settings.clone(),
            });
            self.mcp_live_entries = sync_res.payload.entries.mcp_servers;
            self.set_notice("MCP", t("已删除 MCP 服务器并同步。"), "ok", cx);
        } else {
            self.set_notice("MCP", saved.message, "failed", cx);
        }
    }

    pub fn sync_mcp_to_live(&mut self, cx: &mut Context<Self>) {
        let res = commands::sync_live_context_entries(ContextSettingsRequest {
            settings: self.settings.clone(),
        });
        let status = res.status.clone();
        let msg = res.message.clone();
        self.mcp_live_entries = res.payload.entries.mcp_servers;
        self.set_notice("MCP", msg, &status, cx);
    }

    pub fn preview_mcp_json(&mut self, json_text: String, cx: &mut Context<Self>) {
        let res = commands::preview_mcp_servers_json(json_text);
        let status = res.status.clone();
        let msg = res.message.clone();
        self.mcp_import_preview = Some(res.payload);
        self.set_notice("MCP JSON", msg, &status, cx);
    }

    pub fn import_mcp_json(&mut self, json_text: String, cx: &mut Context<Self>) {
        let res = commands::import_mcp_servers_json(McpImportRequest {
            settings: self.settings.clone(),
            json: json_text,
        });
        if res.status != "ok" {
            self.set_notice("MCP JSON", res.message, "failed", cx);
            return;
        }
        let msg = res.message.clone();
        let saved = commands::save_settings(res.payload.settings);
        if saved.status == "ok" {
            self.settings = saved.payload.settings;
            self.mcp_entries = res.payload.entries.mcp_servers;
            let sync_res = commands::sync_live_context_entries(ContextSettingsRequest {
                settings: self.settings.clone(),
            });
            self.mcp_live_entries = sync_res.payload.entries.mcp_servers;
            self.mcp_import_open = false;
            self.mcp_import_preview = None;
            self.set_notice("MCP JSON", msg, "ok", cx);
        } else {
            self.set_notice("MCP JSON", saved.message, "failed", cx);
        }
    }

    // ========================================================================
    // Phase 4B：Skills 技能管理动作
    // ========================================================================

    pub fn load_local_skills(&mut self, cx: &mut Context<Self>) {
        let res = commands::list_installed_skills();
        self.skills_payload = Some(res.payload);
        cx.notify();
    }

    pub fn refresh_skills_remote(&mut self, cx: &mut Context<Self>) {
        if self.skills_loading {
            return;
        }
        self.skills_loading = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::refresh_skill_catalog().await },
            |store, res, cx| {
                store.skills_loading = false;
                let status = res.status.clone();
                let msg = res.message.clone();
                store.skills_payload = Some(res.payload);
                store.set_notice("Skills", msg, &status, cx);
            },
        );
    }

    pub fn install_or_update_skill(
        &mut self,
        repo_key: String,
        id: String,
        is_update: bool,
        cx: &mut Context<Self>,
    ) {
        if self.skills_busy_id.is_some() {
            return;
        }
        self.skills_busy_id = Some(id.clone());
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                if is_update {
                    commands::update_skill(repo_key, id).await
                } else {
                    commands::install_skill(repo_key, id).await
                }
            },
            |store, res, cx| {
                store.skills_busy_id = None;
                let status = res.status.clone();
                let msg = res.message.clone();
                store.skills_payload = Some(res.payload);
                store.set_notice("Skills", msg, &status, cx);
            },
        );
    }

    pub fn toggle_skill_enabled(&mut self, id: String, enabled: bool, cx: &mut Context<Self>) {
        let res = commands::set_skill_enabled(id, enabled);
        let status = res.status.clone();
        let msg = res.message.clone();
        self.skills_payload = Some(res.payload);
        self.set_notice("Skills", msg, &status, cx);
    }

    pub fn uninstall_skill_by_id(&mut self, id: String, cx: &mut Context<Self>) {
        let res = commands::uninstall_skill(id);
        let status = res.status.clone();
        let msg = res.message.clone();
        self.skills_payload = Some(res.payload);
        self.set_notice("Skills", msg, &status, cx);
    }

    pub fn restore_skill_from_backup(&mut self, backup_id: String, cx: &mut Context<Self>) {
        let res = commands::restore_skill_backup(backup_id);
        let status = res.status.clone();
        let msg = res.message.clone();
        self.skills_payload = Some(res.payload);
        self.set_notice("Skills", msg, &status, cx);
    }

    pub fn delete_skill_backup_by_id(&mut self, backup_id: String, cx: &mut Context<Self>) {
        let res = commands::delete_skill_backup(backup_id);
        let status = res.status.clone();
        let msg = res.message.clone();
        self.skills_payload = Some(res.payload);
        self.set_notice("Skills", msg, &status, cx);
    }

    pub fn upsert_skill_repo_entry(&mut self, repo: SkillRepo, cx: &mut Context<Self>) {
        let res = commands::upsert_skill_repo(repo);
        let status = res.status.clone();
        let msg = res.message.clone();
        self.skills_payload = Some(res.payload);
        self.set_notice("Skills", msg, &status, cx);
    }

    pub fn delete_skill_repo_by_key(&mut self, key: String, cx: &mut Context<Self>) {
        let res = commands::delete_skill_repo(key);
        let status = res.status.clone();
        let msg = res.message.clone();
        self.skills_payload = Some(res.payload);
        self.set_notice("Skills", msg, &status, cx);
    }

    // ========================================================================
    // Phase 4C：本地会话管理动作
    // ========================================================================

    pub fn refresh_sessions(
        &mut self,
        append_more: bool,
        show_toast: bool,
        cx: &mut Context<Self>,
    ) {
        if self.sessions_loading {
            return;
        }
        self.sessions_loading = true;
        let offset = if append_more {
            self.sessions_payload
                .as_ref()
                .map(|p| p.sessions.len())
                .unwrap_or(0)
        } else {
            0
        };
        cx.notify();

        self.spawn_tokio(
            cx,
            async move {
                tokio::task::spawn_blocking(move || {
                    commands::list_local_sessions(Some(ListLocalSessionsRequest {
                        offset,
                        limit: 100,
                    }))
                })
                .await
            },
            move |store, join_res, cx| {
                store.sessions_loading = false;
                if let Ok(res) = join_res {
                    let status = res.status.clone();
                    let msg = res.message.clone();
                    if append_more
                        && let Some(prev) = &mut store.sessions_payload
                    {
                        for item in res.payload.sessions {
                            if !prev.sessions.iter().any(|s| s.id == item.id) {
                                prev.sessions.push(item);
                            }
                        }
                        prev.has_more = res.payload.has_more;
                        prev.total_count = res.payload.total_count;
                    } else {
                        store.sessions_payload = Some(res.payload);
                    }
                    if show_toast {
                        store.set_notice(t("会话管理"), msg, &status, cx);
                    } else {
                        cx.notify();
                    }
                } else {
                    cx.notify();
                }
            },
        );
    }

    pub fn confirm_delete_session(&mut self, session: LocalSession, cx: &mut Context<Self>) {
        self.session_delete_confirm = None;
        let target_id = session.id.clone();
        let req = DeleteLocalSessionRequest {
            session_id: session.id,
            title: session.title,
            db_path: (!session.db_path.trim().is_empty()).then_some(session.db_path),
        };
        let res = commands::delete_local_session(req);
        if res.status == "ok"
            && let Some(payload) = &mut self.sessions_payload {
                payload.sessions.retain(|s| s.id != target_id);
                payload.total_count = payload.total_count.saturating_sub(1);
            }
        self.set_notice(t("删除会话"), res.message, &res.status, cx);
    }

    pub fn run_repair_session_index(&mut self, cx: &mut Context<Self>) {
        if self.session_repair_busy {
            return;
        }
        self.session_repair_busy = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::repair_session_index().await },
            |store, res, cx| {
                store.session_repair_busy = false;
                store.refresh_sessions(false, false, cx);
                store.set_notice(t("修复会话索引"), res.message, &res.status, cx);
            },
        );
    }

    pub fn preview_stale_session_index(&mut self, cx: &mut Context<Self>) {
        if self.session_repair_busy {
            return;
        }
        self.session_repair_busy = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::preview_session_index_cleanup().await },
            |store, res, cx| {
                store.session_repair_busy = false;
                if res.status == "ok"
                    && let Ok(parsed) =
                        serde_json::from_value::<SessionIndexCleanupPreview>(res.payload)
                {
                    store.session_cleanup_preview = Some(parsed);
                }
                store.set_notice(t("检查失效索引"), res.message, &res.status, cx);
            },
        );
    }

    pub fn apply_stale_session_cleanup(&mut self, cx: &mut Context<Self>) {
        let Some(preview) = self.session_cleanup_preview.take() else {
            return;
        };
        if preview.candidates.is_empty() {
            cx.notify();
            return;
        }
        self.session_repair_busy = true;
        let sha = preview.snapshot_sha256;
        let ids: Vec<String> = preview.candidates.into_iter().map(|c| c.id).collect();
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::apply_session_index_cleanup(sha, ids).await },
            |store, res, cx| {
                store.session_repair_busy = false;
                store.refresh_sessions(false, false, cx);
                store.set_notice(t("清理失效索引"), res.message, &res.status, cx);
            },
        );
    }

    // ========================================================================
    // Phase 5A：Codex 增强动作 (Enhance)
    // ========================================================================

    pub fn refresh_enhance_page(&mut self, cx: &mut Context<Self>) {
        self.refresh_settings_silent(cx);
        self.sensevoice_status = commands::dictation_local_model_status();
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::native_browser_status().await },
            |store, diag, cx| {
                store.native_browser_diag = Some(diag);
                cx.notify();
            },
        );
    }

    pub fn persist_settings_with_notice(
        &mut self,
        next: BackendSettings,
        title: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let saved = commands::save_settings(next);
        if saved.status == "ok" {
            self.settings = saved.payload.settings;
            self.user_scripts_inventory = parse_user_script_inventory(&saved.payload.user_scripts);
            self.set_notice(title, saved.message, "ok", cx);
        } else {
            self.set_notice(title, saved.message, "failed", cx);
        }
    }

    pub fn download_sensevoice_model(&mut self, cx: &mut Context<Self>) {
        if self.sensevoice_downloading {
            return;
        }
        self.sensevoice_downloading = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::download_dictation_local_model().await },
            |store, res, cx| {
                store.sensevoice_downloading = false;
                store.sensevoice_status = commands::dictation_local_model_status();
                store.set_notice(t("离线语音模型"), res.message, &res.status, cx);
            },
        );
    }

    pub fn test_stepwise_now(&mut self, draft: BackendSettings, cx: &mut Context<Self>) {
        if self.stepwise_testing {
            return;
        }
        self.stepwise_testing = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::test_stepwise_settings(draft).await },
            |store, res, cx| {
                store.stepwise_testing = false;
                store.set_notice(t("下一步建议测试"), res.message, &res.status, cx);
            },
        );
    }

    pub fn reset_image_overlay(&mut self, cx: &mut Context<Self>) {
        let res = commands::reset_image_overlay_settings();
        if res.status == "ok" {
            self.settings = res.payload.settings;
        }
        self.set_notice(t("背景图层"), res.message, &res.status, cx);
    }

    // ========================================================================
    // Phase 5B：用户脚本与脚本市场动作 (UserScripts)
    // ========================================================================

    pub fn refresh_user_scripts_page(&mut self, show_toast: bool, cx: &mut Context<Self>) {
        let load_market = self.market_scripts.is_empty() || show_toast;
        if load_market {
            self.script_market_loading = true;
        }
        cx.notify();

        self.spawn_tokio(
            cx,
            async move {
                let inv_res = commands::refresh_user_script_inventory().await;
                let mkt_res = if load_market {
                    Some(commands::refresh_script_market().await)
                } else {
                    None
                };
                (inv_res, mkt_res)
            },
            move |store, (inv_res, mkt_res), cx| {
                store.script_market_loading = false;
                store.settings = inv_res.payload.settings;
                store.user_scripts_inventory =
                    parse_user_script_inventory(&inv_res.payload.user_scripts);
                if let Some(m) = mkt_res {
                    let parsed = parse_script_market_list(&m.payload.market);
                    if !parsed.is_empty() {
                        store.market_scripts = parsed;
                    }
                }
                if show_toast {
                    store.set_notice(t("拓展"), inv_res.message, &inv_res.status, cx);
                } else {
                    cx.notify();
                }
            },
        );
    }

    pub fn set_user_scripts_master(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let res = commands::set_user_scripts_enabled(enabled);
        if res.status == "ok" {
            self.settings = res.payload.settings;
            self.user_scripts_inventory = parse_user_script_inventory(&res.payload.user_scripts);
        }
        self.set_notice(t("拓展"), res.message, &res.status, cx);
    }

    pub fn set_single_user_script(&mut self, key: String, enabled: bool, cx: &mut Context<Self>) {
        let res = commands::set_user_script_enabled(key, enabled);
        if res.status == "ok" {
            self.settings = res.payload.settings;
            self.user_scripts_inventory = parse_user_script_inventory(&res.payload.user_scripts);
        }
        self.set_notice(t("拓展"), res.message, &res.status, cx);
    }

    pub fn reload_live_user_scripts(&mut self, cx: &mut Context<Self>) {
        self.spawn_tokio(
            cx,
            async move { commands::reload_user_scripts().await },
            |store, res, cx| {
                store.settings = res.payload.settings;
                store.user_scripts_inventory =
                    parse_user_script_inventory(&res.payload.user_scripts);
                store.set_notice(t("重载脚本"), res.message, &res.status, cx);
            },
        );
    }

    pub fn install_market_user_script(&mut self, id: String, cx: &mut Context<Self>) {
        if self.script_installing_id.is_some() {
            return;
        }
        self.script_installing_id = Some(id.clone());
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::install_market_script(id).await },
            |store, res, cx| {
                store.script_installing_id = None;
                store.user_scripts_inventory =
                    parse_user_script_inventory(&res.payload.user_scripts);
                let parsed = parse_script_market_list(&res.payload.market);
                if !parsed.is_empty() {
                    store.market_scripts = parsed;
                }
                store.set_notice(t("脚本市场"), res.message, &res.status, cx);
            },
        );
    }

    pub fn delete_local_user_script(&mut self, key: String, cx: &mut Context<Self>) {
        let res = commands::delete_user_script(key);
        if res.status == "ok" {
            self.settings = res.payload.settings;
            self.user_scripts_inventory = parse_user_script_inventory(&res.payload.user_scripts);
        }
        self.set_notice(t("卸载脚本"), res.message, &res.status, cx);
    }

    // ========================================================================
    // Phase 5C：Codex 插件市场动作 (PluginMarket)
    // ========================================================================

    pub fn load_plugin_market(
        &mut self,
        source: MarketSource,
        force_refresh: bool,
        cx: &mut Context<Self>,
    ) {
        if self.plugin_loading || self.plugin_installing_id.is_some() {
            return;
        }
        self.plugin_source = source;
        self.plugin_loading = true;
        let src_str = source.as_str().to_string();
        cx.notify();

        self.spawn_tokio(
            cx,
            async move { commands::refresh_plugin_market(src_str, force_refresh).await },
            move |store, raw, cx| {
                store.plugin_loading = false;
                let catalog = parse_plugin_market_catalog(&raw);
                let status = if catalog.status.is_empty() {
                    "ok".to_string()
                } else {
                    catalog.status.clone()
                };
                let msg = catalog.message.clone();
                match source {
                    MarketSource::Public => store.plugin_catalog_public = Some(catalog),
                    MarketSource::Full => store.plugin_catalog_full = Some(catalog),
                }
                if force_refresh && !msg.is_empty() {
                    store.set_notice(t("Codex 插件市场"), msg, &status, cx);
                } else {
                    cx.notify();
                }
            },
        );
    }

    pub fn install_plugin_item(&mut self, id: String, cx: &mut Context<Self>) {
        if self.plugin_installing_id.is_some() || self.plugin_loading {
            return;
        }
        let source = self.plugin_source;
        let src_str = source.as_str().to_string();
        self.plugin_installing_id = Some(id.clone());
        cx.notify();

        self.spawn_tokio(
            cx,
            async move {
                let inst_res = commands::install_plugin_market_item(src_str.clone(), id).await;
                let refreshed = commands::refresh_plugin_market(src_str, false).await;
                (inst_res, refreshed)
            },
            move |store, (inst_res, refreshed), cx| {
                store.plugin_installing_id = None;
                let catalog = parse_plugin_market_catalog(&refreshed);
                match source {
                    MarketSource::Public => store.plugin_catalog_public = Some(catalog),
                    MarketSource::Full => store.plugin_catalog_full = Some(catalog),
                }
                let status = inst_res
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("ok")
                    .to_string();
                let default_msg = t("插件安装流程已完成。");
                let msg = inst_res
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&default_msg)
                    .to_string();
                store.set_notice(t("Codex 插件市场"), msg, &status, cx);
            },
        );
    }

    // ========================================================================
    // Phase 5D：AI Agent 缓存清理动作 (AgentCache)
    // ========================================================================

    pub fn scan_agent_cache_now(&mut self, cx: &mut Context<Self>) {
        if self.cache_scanning || self.cache_cleaning {
            return;
        }
        self.cache_scanning = true;
        self.cache_confirm_open = false;
        cx.notify();

        self.spawn_tokio(
            cx,
            async move { commands::scan_agent_cache().await },
            |store, res, cx| {
                store.cache_scanning = false;
                if let Some(report) = parse_agent_cache_scan_payload(&res.payload) {
                    store.cache_selected_ids = recommended_cache_selection(&report.groups, false);
                    store.cache_report = Some(report);
                }
                cx.notify();
            },
        );
    }

    pub fn clean_selected_agent_cache(&mut self, cx: &mut Context<Self>) {
        let Some(report) = &self.cache_report else {
            return;
        };
        if self.cache_selected_ids.is_empty() || self.cache_cleaning {
            return;
        }
        let scan_id = report.scan_id.clone();
        let group_ids: Vec<String> = self.cache_selected_ids.iter().cloned().collect();
        self.cache_cleaning = true;
        self.cache_confirm_open = false;
        cx.notify();

        self.spawn_tokio(
            cx,
            async move {
                let clean_res = commands::clean_agent_cache(scan_id, group_ids, true).await;
                let rescan_res = commands::scan_agent_cache().await;
                (clean_res, rescan_res)
            },
            |store, (clean_res, rescan_res), cx| {
                store.cache_cleaning = false;
                if let Some(report) = parse_agent_cache_scan_payload(&rescan_res.payload) {
                    store.cache_selected_ids = recommended_cache_selection(&report.groups, false);
                    store.cache_report = Some(report);
                }
                store.set_notice(
                    t("AI Agent 缓存清理"),
                    clean_res.message,
                    &clean_res.status,
                    cx,
                );
            },
        );
    }

    // ========================================================================
    // Phase 5E：安装维护动作 (Maintenance)
    // ========================================================================

    pub fn refresh_maintenance_page(&mut self, show_toast: bool, cx: &mut Context<Self>) {
        self.refresh_settings_silent(cx);
        self.watcher_state = Some(commands::load_watcher_state().payload);
        self.auto_takeover_state = Some(commands::load_auto_takeover_state().payload);
        self.refresh_overview(show_toast, cx);
    }

    pub fn repair_shortcuts_now(&mut self, cx: &mut Context<Self>) {
        if self.shortcuts_repairing {
            return;
        }
        self.shortcuts_repairing = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                let rep = commands::repair_shortcuts().await;
                let ov = commands::load_overview().await;
                (rep, ov)
            },
            |store, (rep, ov), cx| {
                store.shortcuts_repairing = false;
                store.overview = Some(ov.payload);
                store.set_notice(t("修复快捷方式"), rep.message, &rep.status, cx);
            },
        );
    }

    pub fn set_login_startup(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let res = commands::set_watcher_enabled(enabled);
        let status = res.status.clone();
        let msg = res.message.clone();
        self.watcher_state = Some(res.payload);
        self.set_notice(t("开机自启"), msg, &status, cx);
    }

    pub fn set_auto_takeover_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let mut next = self.settings.clone();
        next.codex_app_auto_takeover = enabled;
        let saved = commands::save_settings(next);
        if saved.status == "ok" {
            self.settings = saved.payload.settings;
            if enabled {
                swivox_backend::auto_takeover::start_supervisor();
            } else {
                swivox_backend::auto_takeover::stop_supervisor();
            }
            self.auto_takeover_state = Some(commands::load_auto_takeover_state().payload);
        }
        self.set_notice(t("自动接管官方 App"), saved.message, &saved.status, cx);
    }

    pub fn trigger_takeover_now(&mut self, cx: &mut Context<Self>) {
        let res = commands::take_over_codex_now();
        let status = res.status.clone();
        let msg = res.message.clone();
        self.auto_takeover_state = Some(res.payload);
        self.set_notice(t("立即接管"), msg, &status, cx);
    }

    pub fn pause_takeover_instance(&mut self, cx: &mut Context<Self>) {
        let res = commands::pause_auto_takeover_for_instance();
        let status = res.status.clone();
        let msg = res.message.clone();
        self.auto_takeover_state = Some(res.payload);
        self.set_notice(t("暂停接管"), msg, &status, cx);
    }

    pub fn sync_history_providers_now(&mut self, cx: &mut Context<Self>) {
        if self.provider_sync_busy {
            return;
        }
        self.provider_sync_busy = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::sync_providers_now(None).await },
            |store, res, cx| {
                store.provider_sync_busy = false;
                store.set_notice(t("历史会话供应商对齐"), res.message, &res.status, cx);
            },
        );
    }

    // ========================================================================
    // Phase 5F：关于、日志与在线更新动作 (About)
    // ========================================================================

    pub fn refresh_about_page(&mut self, show_toast: bool, cx: &mut Context<Self>) {
        let logs_res = commands::read_latest_logs(LogRequest { lines: 200 });
        self.logs_payload = Some(logs_res.payload);
        if show_toast {
            self.set_notice(t("运行日志"), logs_res.message, &logs_res.status, cx);
        } else {
            cx.notify();
        }
    }

    pub fn clear_app_logs(&mut self, cx: &mut Context<Self>) {
        let res = commands::clear_logs();
        let status = res.status.clone();
        let msg = res.message.clone();
        self.logs_payload = Some(res.payload);
        self.set_notice(t("清空日志"), msg, &status, cx);
    }

    pub fn copy_diagnostics_report(&mut self, cx: &mut Context<Self>) {
        let res = commands::copy_diagnostics();
        if res.status == "ok" {
            cx.write_to_clipboard(ClipboardItem::new_string(res.payload.report));
        }
        self.set_notice(t("复制诊断报告"), res.message, &res.status, cx);
    }

    pub fn check_for_updates_now(&mut self, cx: &mut Context<Self>) {
        if self.checking_update {
            return;
        }
        self.checking_update = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::check_update().await },
            |store, res, cx| {
                store.checking_update = false;
                if let Ok(info) = serde_json::from_value::<UpdateCheckView>(res.payload) {
                    store.update_info = Some(info);
                }
                store.set_notice(t("检查更新"), res.message, &res.status, cx);
            },
        );
    }

    pub fn install_available_update(&mut self, cx: &mut Context<Self>) {
        let Some(info) = &self.update_info else {
            return;
        };
        if !info.update_available || self.installing_update {
            return;
        }
        let release = swivox_core::update::Release {
            version: info.latest_version.clone().unwrap_or_default(),
            url: info.asset_url.clone().unwrap_or_default(),
            body: info.release_summary.clone(),
            asset_name: info.asset_name.clone(),
            asset_url: info.asset_url.clone(),
        };
        self.installing_update = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::perform_update(Some(release)).await },
            |store, res, cx| {
                store.installing_update = false;
                let launched = res
                    .payload
                    .get("launched")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                store.set_notice(t("执行更新"), res.message, &res.status, cx);
                // macOS 由更新助手替换应用；Windows 安装器会等待 swivox.exe 退出，
                // 主程序不退出会把安装向导卡在「等待程序关闭」。
                if res.status == "ok" && launched && (cfg!(target_os = "macos") || cfg!(windows)) {
                    swivox_backend::run_graceful_shutdown();
                    cx.quit();
                }
            },
        );
    }

    // ========================================================================
    // Phase 5G：全局设置动作 (Settings)
    // ========================================================================

    pub fn add_or_update_proxy_node(
        &mut self,
        id: Option<String>,
        name: String,
        url: String,
        cx: &mut Context<Self>,
    ) {
        let res = commands::upsert_network_proxy_node(id, name, url, None);
        let status = res.status.clone();
        let msg = res.message.clone();
        self.network_proxy_snapshot = res.payload;
        self.official_snapshot = Some(commands::load_official_accounts().payload);
        if !self.active_tool.is_empty() && self.active_tool != "codex" {
            self.refresh_standard_plugin_workspace(cx);
        }
        self.reload_lamplighter_local(cx);
        self.set_notice(t("代理节点列表"), msg, &status, cx);
    }

    pub fn remove_proxy_node(&mut self, node_id: String, cx: &mut Context<Self>) {
        let res = commands::delete_network_proxy_node(node_id);
        let status = res.status.clone();
        let msg = res.message.clone();
        self.network_proxy_snapshot = res.payload;
        self.official_snapshot = Some(commands::load_official_accounts().payload);
        if !self.active_tool.is_empty() && self.active_tool != "codex" {
            self.refresh_standard_plugin_workspace(cx);
        }
        self.reload_lamplighter_local(cx);
        self.set_notice(t("代理节点列表"), msg, &status, cx);
    }

    pub fn update_self_or_client_proxy_assignment(
        &mut self,
        slot: &str,
        selection: String,
        cx: &mut Context<Self>,
    ) {
        self.update_self_or_client_proxy_assignment_by_key(slot, selection, cx);
    }

    pub fn update_self_or_client_proxy_assignment_by_key(
        &mut self,
        slot: &str,
        selection: String,
        cx: &mut Context<Self>,
    ) {
        let mut app_self = self.network_proxy_snapshot.config.app_self_proxy.clone();
        let mut clients: ClientProxyAssignments =
            self.network_proxy_snapshot.config.clients.clone();
        match slot {
            "app_self" => app_self = selection,
            "codex" => clients.codex = selection,
            "codex_ignition" => clients.codex_ignition = selection,
            "antigravity_desktop" => {
                clients.antigravity_desktop = selection;
                swivox_core::antigravity::clear_legacy_launch_proxy_override();
            }
            "antigravity_ide" => {
                clients.antigravity_ide = selection;
                swivox_core::antigravity::clear_legacy_launch_proxy_override();
            }
            "antigravity_ignition" | "antigravity_oauth" => {
                clients.antigravity_ignition = selection
            }
            "gemini_app" => clients.gemini_app = selection,
            "gemini_ignition" => clients.gemini_ignition = selection,
            other => {
                clients.extra_clients.insert(other.to_string(), selection);
            }
        }
        let res = commands::save_network_proxy_assignments(app_self, clients);
        let status = res.status.clone();
        let msg = res.message.clone();
        self.network_proxy_snapshot = res.payload;
        self.official_snapshot = Some(commands::load_official_accounts().payload);
        if !self.active_tool.is_empty() && self.active_tool != "codex" {
            if slot == "gemini_app" && self.active_tool == "gemini" {
                let expected_id = "gemini".to_string();
                self.spawn_tokio(
                    cx,
                    async move {
                        gemini_commands::invoke_standard_plugin_custom_action(
                            "gemini".to_string(),
                            "sync_proxy_bridge_slot".to_string(),
                            None,
                        )
                        .await
                    },
                    move |store, res, cx| {
                        if store.active_tool == expected_id {
                            store.std_plugin_snapshot = Some(res.payload.snapshot);
                        }
                        if res.status == "ok" && res.message.contains("ProxyBridge") {
                            store.set_notice(t("客户端代理隔离"), res.message, &res.status, cx);
                        } else {
                            cx.notify();
                        }
                    },
                );
            } else {
                self.refresh_standard_plugin_workspace(cx);
            }
        }
        self.reload_lamplighter_local(cx);
        self.set_notice(t("客户端代理隔离"), msg, &status, cx);
    }

    pub fn is_proxy_testing(&self, target_key: &str) -> bool {
        self.proxy_testing_targets.contains(target_key)
    }

    pub fn test_proxy_url_for_target(
        &mut self,
        target_key: impl Into<String>,
        url: String,
        cx: &mut Context<Self>,
    ) {
        let key = target_key.into();
        if !self.proxy_testing_targets.insert(key.clone()) {
            return;
        }
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { commands::test_launch_proxy(url).await },
            move |store, res, cx| {
                store.proxy_testing_targets.remove(&key);
                store.set_notice(t("代理连通性测试"), res.message, &res.status, cx);
            },
        );
    }

    pub fn reset_all_settings_now(&mut self, cx: &mut Context<Self>) {
        self.reset_confirm_open = false;
        let res = commands::reset_settings();
        if res.status == "ok" {
            self.settings = res.payload.settings;
            self.user_scripts_inventory = parse_user_script_inventory(&res.payload.user_scripts);
        }
        self.set_notice(t("重置设置"), res.message, &res.status, cx);
    }

    // =========================================================================
    // Lamplighter（点灯人）操作集
    // =========================================================================

    pub fn reload_lamplighter_local(&mut self, cx: &mut Context<Self>) {
        let hrs = self.lamplighter_history_hours;
        let cid = self.active_lamplighter_client_id();
        let filter = (!cid.is_empty()).then_some(cid);
        self.lamplighter_last_seen_revision = swivox_core::lamplighter::snapshot_revision();
        self.lamplighter_snapshot = Some(
            lamplighter_commands::load_lamplighter_client_snapshot(filter, hrs)
                .payload
                .snapshot,
        );
        cx.notify();
    }

    pub fn set_lamplighter_history_hours(&mut self, hours: u64, cx: &mut Context<Self>) {
        self.lamplighter_history_hours = hours;
        self.reload_lamplighter_local(cx);
    }

    pub fn refresh_lamplighter_silent(&mut self, cx: &mut Context<Self>) {
        if self.lamplighter_loading {
            return;
        }
        self.lamplighter_loading = true;
        let hrs = self.lamplighter_history_hours;
        let cid = self.active_lamplighter_client_id();
        let filter = (!cid.is_empty()).then_some(cid.clone());
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { lamplighter_commands::refresh_lamplighter_client(filter, hrs).await },
            move |store, res, cx| {
                store.lamplighter_loading = false;
                store.lamplighter_last_seen_revision = swivox_core::lamplighter::snapshot_revision();
                if store.active_lamplighter_client_id() == cid {
                    store.lamplighter_snapshot = Some(res.payload.snapshot);
                } else {
                    store.reload_lamplighter_local(cx);
                }
                cx.notify();
            },
        );
    }

    pub fn refresh_lamplighter_remote(&mut self, cx: &mut Context<Self>) {
        if self.lamplighter_loading {
            return;
        }
        self.lamplighter_loading = true;
        let hrs = self.lamplighter_history_hours;
        let cid = self.active_lamplighter_client_id();
        let filter = (!cid.is_empty()).then_some(cid.clone());
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { lamplighter_commands::refresh_lamplighter_client(filter, hrs).await },
            move |store, res, cx| {
                store.lamplighter_loading = false;
                store.lamplighter_last_seen_revision = swivox_core::lamplighter::snapshot_revision();
                if store.active_lamplighter_client_id() == cid {
                    store.lamplighter_snapshot = Some(res.payload.snapshot);
                } else {
                    store.reload_lamplighter_local(cx);
                }
                store.set_notice(t("点灯人监控"), res.message, &res.status, cx);
            },
        );
    }

    pub fn manual_ignite_lamplighter_group(&mut self, group_key: String, cx: &mut Context<Self>) {
        if self.lamplighter_igniting_key.is_some() {
            return;
        }
        self.lamplighter_igniting_key = Some(group_key.clone());
        let hrs = self.lamplighter_history_hours;
        let cid = self.active_lamplighter_client_id();
        let filter = (!cid.is_empty()).then_some(cid.clone());
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                lamplighter_commands::ignite_lamplighter_group_for_client(group_key, filter, hrs)
                    .await
            },
            move |store, res, cx| {
                store.lamplighter_igniting_key = None;
                store.lamplighter_last_seen_revision = swivox_core::lamplighter::snapshot_revision();
                if store.active_lamplighter_client_id() == cid {
                    store.lamplighter_snapshot = Some(res.payload.snapshot);
                } else {
                    store.reload_lamplighter_local(cx);
                }
                store.set_notice(t("立即点火"), res.message, &res.status, cx);
            },
        );
    }

    pub fn save_lamplighter_config(&mut self, cfg: LamplighterConfig, cx: &mut Context<Self>) {
        let hrs = self.lamplighter_history_hours;
        let cid = self.active_lamplighter_client_id();
        let filter = (!cid.is_empty()).then_some(cid);
        let res = lamplighter_commands::save_lamplighter_config_for_client(cfg, filter, hrs);
        self.lamplighter_last_seen_revision = swivox_core::lamplighter::snapshot_revision();
        self.lamplighter_config_version = self.lamplighter_config_version.wrapping_add(1);
        self.lamplighter_snapshot = Some(res.payload.snapshot);
        self.set_notice(t("点灯人设置"), res.message, &res.status, cx);
    }

    pub fn test_lamplighter_push(&mut self, cfg: LamplighterConfig, cx: &mut Context<Self>) {
        let hrs = self.lamplighter_history_hours;
        let cid = self.active_lamplighter_client_id();
        let expected_cid = cid.clone();
        let filter = (!cid.is_empty()).then_some(cid);
        self.spawn_tokio(
            cx,
            async move {
                lamplighter_commands::test_lamplighter_notification_for_client(cfg, filter, hrs)
                    .await
            },
            move |store, res, cx| {
                if store.active_lamplighter_client_id() == expected_cid {
                    store.lamplighter_snapshot = Some(res.payload.snapshot);
                } else {
                    store.reload_lamplighter_local(cx);
                }
                store.set_notice(t("测试推送"), res.message, &res.status, cx);
            },
        );
    }

    // =========================================================================
    // 插件中心（Plugin Center）操作集
    // =========================================================================

    fn apply_plugin_catalog_update(
        &mut self,
        payload: plugin_commands::PluginCatalogPayload,
        preferred_tool: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let prev_tool = self.active_tool.clone();
        self.provider_plugins = payload.plugins;
        self.plugin_sources = payload.sources;
        self.tool_entries = payload.tools_payload.tools;
        if let Some(pref) = preferred_tool
            && self.tool_entries.iter().any(|t| t.id == pref)
        {
            self.active_tool = pref.to_string();
        } else {
            self.active_tool = payload.tools_payload.active_tool;
        }
        for entry in &mut self.tool_entries {
            entry.active = entry.id == self.active_tool;
        }
        if self.active_tool != prev_tool {
            self.reset_standard_plugin_transient_state(Some(prev_tool));
        }
        if self.active_tool == "codex" && self.overview.is_none() {
            self.refresh_overview(false, cx);
        } else if !self.active_tool.is_empty()
            && self.active_tool != "codex"
            && self.std_plugin_snapshot.is_none()
        {
            self.refresh_standard_plugin_workspace(cx);
        }
        self.cache_report = None;
        self.reload_lamplighter_local(cx);
        if self.active_tool.is_empty() && !self.route.is_global() {
            self.route = Route::PluginCenter;
            self.global_origin_was_plugin_center = true;
        } else if !self.route.is_global() && !self.route.visible_for_tool(&self.active_tool) {
            self.route = Route::Overview;
        }
        cx.notify();
    }

    pub fn refresh_provider_plugins_local(&mut self, cx: &mut Context<Self>) {
        let res = plugin_commands::list_provider_plugins();
        self.apply_plugin_catalog_update(res.payload, None, cx);
    }

    pub fn refresh_provider_plugins_remote(
        &mut self,
        fetch_remote_index: bool,
        cx: &mut Context<Self>,
    ) {
        if self.plugin_catalog_refreshing {
            return;
        }
        self.plugin_catalog_refreshing = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { plugin_commands::refresh_provider_plugins_catalog(fetch_remote_index).await },
            move |store, res, cx| {
                store.plugin_catalog_refreshing = false;
                let status = res.status.clone();
                let msg = res.message.clone();
                store.apply_plugin_catalog_update(res.payload, None, cx);
                if fetch_remote_index {
                    store.set_notice(t("插件中心"), msg, &status, cx);
                }
            },
        );
    }

    pub fn install_catalog_provider_plugin(
        &mut self,
        plugin_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.plugin_installing_id.is_some() {
            return;
        }
        let pref_id = plugin_id.clone();
        self.plugin_installing_id = Some(plugin_id.clone());
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { plugin_commands::install_catalog_provider_plugin(plugin_id).await },
            move |store, res, cx| {
                store.plugin_installing_id = None;
                let status = res.status.clone();
                let msg = res.message.clone();
                let pref = (status == "ok").then_some(pref_id.as_str());
                store.apply_plugin_catalog_update(res.payload, pref, cx);
                store.set_notice(t("插件中心"), msg, &status, cx);
            },
        );
    }

    pub fn check_single_provider_plugin_update(
        &mut self,
        plugin_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.plugin_installing_id.is_some() || self.plugin_catalog_refreshing {
            return;
        }
        let check_token = format!("check:{plugin_id}");
        let pref_id = plugin_id.clone();
        self.plugin_installing_id = Some(check_token);
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { plugin_commands::check_and_update_single_plugin(plugin_id).await },
            move |store, res, cx| {
                store.plugin_installing_id = None;
                let status = res.status.clone();
                let msg = res.message.clone();
                let pref = (status == "ok").then_some(pref_id.as_str());
                store.apply_plugin_catalog_update(res.payload, pref, cx);
                store.set_notice(t("插件更新"), msg, &status, cx);
            },
        );
    }

    pub fn update_all_official_provider_plugins(&mut self, cx: &mut Context<Self>) {
        if self.plugin_installing_id.is_some() || self.plugin_catalog_refreshing {
            return;
        }
        self.plugin_installing_id = Some("__batch_official__".to_string());
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { plugin_commands::update_all_compatible_official_plugins().await },
            |store, res, cx| {
                store.plugin_installing_id = None;
                let status = res.status.clone();
                let msg = res.message.clone();
                store.apply_plugin_catalog_update(res.payload, None, cx);
                store.set_notice(t("插件中心"), msg, &status, cx);
            },
        );
    }

    pub fn rollback_provider_plugin(&mut self, plugin_id: String, cx: &mut Context<Self>) {
        if self.plugin_installing_id.is_some() {
            return;
        }
        let rb_id = format!("rollback:{plugin_id}");
        let pref_id = plugin_id.clone();
        self.plugin_installing_id = Some(rb_id);
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { plugin_commands::rollback_provider_plugin(plugin_id).await },
            move |store, res, cx| {
                store.plugin_installing_id = None;
                let status = res.status.clone();
                let msg = res.message.clone();
                let pref = (status == "ok").then_some(pref_id.as_str());
                store.apply_plugin_catalog_update(res.payload, pref, cx);
                store.set_notice(t("插件中心"), msg, &status, cx);
            },
        );
    }

    pub fn confirm_third_party_plugin_install(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_3p_plugin_trust.take() else {
            return;
        };
        cx.notify();
        match pending {
            PendingThirdPartyPluginTrust::Catalog { plugin_id, .. } => {
                self.install_catalog_provider_plugin(plugin_id, cx);
            }
            PendingThirdPartyPluginTrust::Url { url, sha256 } => {
                if self.plugin_installing_id.is_some() {
                    return;
                }
                self.plugin_installing_id = Some("3p-url".to_string());
                cx.notify();
                self.spawn_tokio(
                    cx,
                    async move { plugin_commands::install_third_party_plugin_url(url, sha256).await },
                    |store, res, cx| {
                        store.plugin_installing_id = None;
                        let status = res.status.clone();
                        let msg = res.message.clone();
                        if status == "ok" {
                            store.plugin_3p_modal_open = false;
                        }
                        store.apply_plugin_catalog_update(res.payload, None, cx);
                        store.set_notice(t("插件中心"), msg, &status, cx);
                    },
                );
            }
            PendingThirdPartyPluginTrust::LocalPath { path } => {
                if self.plugin_installing_id.is_some() {
                    return;
                }
                self.plugin_installing_id = Some("3p-local".to_string());
                cx.notify();
                self.spawn_tokio(
                    cx,
                    async move { plugin_commands::install_third_party_plugin_path(&path).await },
                    |store, res, cx| {
                        store.plugin_installing_id = None;
                        let status = res.status.clone();
                        let msg = res.message.clone();
                        if status == "ok" {
                            store.plugin_3p_modal_open = false;
                        }
                        store.apply_plugin_catalog_update(res.payload, None, cx);
                        store.set_notice(t("插件中心"), msg, &status, cx);
                    },
                );
            }
        }
    }

    pub fn pick_and_install_local_plugin_zip(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |weak, cx| {
            let picked = rfd::AsyncFileDialog::new()
                .set_title(t("选择本地 .zip 插件包"))
                .add_filter("ZIP", &["zip"])
                .pick_file()
                .await;
            let Some(handle) = picked else {
                return;
            };
            let path = handle.path().to_path_buf();
            let _ = weak.update(cx, |store, cx| {
                store.pending_3p_plugin_trust =
                    Some(PendingThirdPartyPluginTrust::LocalPath { path });
                cx.notify();
            });
        })
        .detach();
    }

    pub fn pick_and_install_local_plugin_folder(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |weak, cx| {
            let picked = rfd::AsyncFileDialog::new()
                .set_title(t("选择包含 plugin.json 的插件目录"))
                .pick_folder()
                .await;
            let Some(handle) = picked else {
                return;
            };
            let path = handle.path().to_path_buf();
            let _ = weak.update(cx, |store, cx| {
                store.pending_3p_plugin_trust =
                    Some(PendingThirdPartyPluginTrust::LocalPath { path });
                cx.notify();
            });
        })
        .detach();
    }

    pub fn add_custom_plugin_source(
        &mut self,
        name: String,
        index_url: String,
        cx: &mut Context<Self>,
    ) {
        if self.plugin_catalog_refreshing {
            return;
        }
        self.plugin_catalog_refreshing = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { plugin_commands::add_custom_plugin_source(name, index_url).await },
            |store, res, cx| {
                store.plugin_catalog_refreshing = false;
                let status = res.status.clone();
                let msg = res.message.clone();
                store.apply_plugin_catalog_update(res.payload, None, cx);
                store.set_notice(t("插件中心"), msg, &status, cx);
            },
        );
    }

    pub fn remove_custom_plugin_source(&mut self, source_id: String, cx: &mut Context<Self>) {
        if self.plugin_catalog_refreshing {
            return;
        }
        self.plugin_catalog_refreshing = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { plugin_commands::delete_custom_plugin_source(source_id).await },
            |store, res, cx| {
                store.plugin_catalog_refreshing = false;
                let status = res.status.clone();
                let msg = res.message.clone();
                store.apply_plugin_catalog_update(res.payload, None, cx);
                store.set_notice(t("插件中心"), msg, &status, cx);
            },
        );
    }

    pub fn toggle_provider_plugin(
        &mut self,
        plugin_id: String,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let pref_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move { plugin_commands::set_provider_plugin_enabled(plugin_id, enabled).await },
            move |store, res, cx| {
                let status = res.status.clone();
                let msg = res.message.clone();
                let pref = enabled.then_some(pref_id.as_str());
                store.apply_plugin_catalog_update(res.payload, pref, cx);
                store.set_notice(t("插件中心"), msg, &status, cx);
            },
        );
    }

    pub fn request_uninstall_provider_plugin(
        &mut self,
        plugin_id: String,
        plugin_name: String,
        cx: &mut Context<Self>,
    ) {
        self.plugin_uninstall_confirm = Some((plugin_id, plugin_name));
        self.plugin_uninstall_purge_data = false;
        cx.notify();
    }

    pub fn confirm_uninstall_provider_plugin(&mut self, cx: &mut Context<Self>) {
        let Some((plugin_id, _)) = self.plugin_uninstall_confirm.take() else {
            return;
        };
        let purge = self.plugin_uninstall_purge_data;
        self.plugin_uninstall_purge_data = false;
        let uninstalled_id = plugin_id.clone();
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { plugin_commands::uninstall_provider_plugin(plugin_id, purge).await },
            move |store, res, cx| {
                let status = res.status.clone();
                let msg = res.message.clone();
                if store
                    .std_plugin_snapshot
                    .as_ref()
                    .is_some_and(|s| s.plugin_id == uninstalled_id)
                {
                    store.std_plugin_snapshot = None;
                    store.std_mcp_snapshot = None;
                    store.std_skills_snapshot = None;
                }
                store.apply_plugin_catalog_update(res.payload, None, cx);
                store.set_notice(t("卸载插件"), msg, &status, cx);
            },
        );
    }

    // =========================================================================
    // 通用标准服务商插件操作集（--stdio-rpc：账号 / OAuth / 配额 / 进程 / 自定义动作 / MCP / Skills）
    // =========================================================================

    fn current_standard_plugin_id(&self) -> Option<String> {
        if self.active_tool.is_empty() || self.active_tool == "codex" {
            None
        } else {
            Some(self.active_tool.clone())
        }
    }

    pub fn refresh_standard_plugin_workspace(&mut self, cx: &mut Context<Self>) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move { gemini_commands::load_standard_plugin_snapshot(plugin_id).await },
            move |store, res, cx| {
                if store.active_tool == expected_id {
                    store.std_plugin_snapshot = Some(res.payload.snapshot);
                }
                let catalog = plugin_commands::list_provider_plugins().payload;
                store.provider_plugins = catalog.plugins;
                store.tool_entries = catalog.tools_payload.tools;
                cx.notify();
            },
        );
    }

    pub fn launch_standard_plugin_target_now(
        &mut self,
        target: String,
        restart_if_running: bool,
        clean_conflict: bool,
        cx: &mut Context<Self>,
    ) {
        if self.std_plugin_launch_pending {
            return;
        }
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.std_plugin_launch_pending = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::launch_standard_plugin_target(
                    plugin_id,
                    target,
                    restart_if_running,
                    clean_conflict,
                )
                .await
            },
            move |store, res, cx| {
                store.std_plugin_launch_pending = false;
                let is_conflict = res.payload.snapshot.detect.launch_conflict;
                let gemini_session_bound = res
                    .payload
                    .snapshot
                    .detect
                    .health_cards
                    .iter()
                    .find(|c| c.id == "gemini-accounts")
                    .is_some_and(|c| c.status == "ok");
                if store.active_tool == expected_id {
                    store.std_plugin_snapshot = Some(res.payload.snapshot);
                }
                let catalog = plugin_commands::list_provider_plugins().payload;
                store.provider_plugins = catalog.plugins;
                store.tool_entries = catalog.tools_payload.tools;
                let tone = if is_conflict {
                    "paused"
                } else {
                    res.status.as_str()
                };
                if expected_id == "gemini" && res.status == "ok" && !gemini_session_bound {
                    store.start_gemini_readiness_watcher("session_bind", cx);
                }
                store.set_notice(t("启动客户端"), res.message, tone, cx);
            },
        );
    }

    pub fn stop_standard_plugin_target_now(&mut self, target: String, cx: &mut Context<Self>) {
        if self.std_plugin_launch_pending {
            return;
        }
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.std_plugin_launch_pending = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { gemini_commands::stop_standard_plugin_target(plugin_id, target).await },
            move |store, res, cx| {
                store.std_plugin_launch_pending = false;
                if store.active_tool == expected_id {
                    store.std_plugin_snapshot = Some(res.payload.snapshot);
                }
                let catalog = plugin_commands::list_provider_plugins().payload;
                store.provider_plugins = catalog.plugins;
                store.tool_entries = catalog.tools_payload.tools;
                store.set_notice(t("停止客户端"), res.message, &res.status, cx);
            },
        );
    }

    pub fn start_standard_plugin_oauth(&mut self, client_key: String, cx: &mut Context<Self>) {
        if self.std_oauth_waiting {
            return;
        }
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let pid_wait = plugin_id.clone();
        let expected_id = plugin_id.clone();
        let ck_opt = (!client_key.trim().is_empty()).then_some(client_key);
        self.std_oauth_reauth_target = None;
        self.std_oauth_waiting = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::start_standard_plugin_oauth(plugin_id, ck_opt, None).await
            },
            move |store, start_res, cx| {
                if start_res.status != "ok" || start_res.payload.session.is_none() {
                    store.std_oauth_waiting = false;
                    store.set_notice(t("账号与配额"), start_res.message, "failed", cx);
                    return;
                }
                let session = start_res.payload.session.unwrap();
                let auth_url = session.verification_uri.clone();
                let login_id = session.login_id.clone();
                store.std_oauth_session = Some(session);
                let _ = commands::open_external_url(auth_url);
                cx.notify();

                let exp_done = expected_id.clone();
                store.spawn_tokio(
                    cx,
                    async move {
                        gemini_commands::complete_standard_plugin_oauth(pid_wait, login_id, None)
                            .await
                    },
                    move |store, done_res, cx| {
                        if store.active_tool != exp_done {
                            return;
                        }
                        if done_res.status == "ok" {
                            store.std_oauth_waiting = false;
                            store.std_oauth_manual_submitting = false;
                            store.std_oauth_session = None;
                            store.std_oauth_reauth_target = None;
                            store.std_plugin_snapshot = Some(done_res.payload.snapshot);
                            store.tool_entries = commands::list_tools().payload.tools;
                            store.reload_lamplighter_local(cx);
                            store.set_notice(t("账号与配额"), done_res.message, "ok", cx);
                        } else if store.std_oauth_manual_submitting {
                            cx.notify();
                        } else if store.std_oauth_session.is_some() {
                            store.std_oauth_waiting = false;
                            store.std_oauth_session = None;
                            store.std_oauth_reauth_target = None;
                            store.set_notice(t("账号与配额"), done_res.message, "failed", cx);
                        } else {
                            store.std_oauth_waiting = false;
                            cx.notify();
                        }
                    },
                );
            },
        );
    }

    pub fn start_standard_plugin_reauth(
        &mut self,
        account_id: String,
        email: String,
        client_key: String,
        cx: &mut Context<Self>,
    ) {
        if self.std_oauth_waiting {
            return;
        }
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let pid_wait = plugin_id.clone();
        let expected_id = plugin_id.clone();
        let target_id = account_id.clone();
        let ck_opt = (!client_key.trim().is_empty()).then_some(client_key);
        self.std_oauth_reauth_target = Some((account_id.clone(), email));
        self.std_oauth_waiting = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::start_standard_plugin_oauth(plugin_id, ck_opt, Some(account_id))
                    .await
            },
            move |store, start_res, cx| {
                if start_res.status != "ok" || start_res.payload.session.is_none() {
                    store.std_oauth_waiting = false;
                    store.std_oauth_reauth_target = None;
                    store.set_notice(t("重新授权"), start_res.message, "failed", cx);
                    return;
                }
                let session = start_res.payload.session.unwrap();
                let auth_url = session.verification_uri.clone();
                let login_id = session.login_id.clone();
                store.std_oauth_session = Some(session);
                let _ = commands::open_external_url(auth_url);
                cx.notify();

                let tid_for_done = target_id.clone();
                let exp_done = expected_id.clone();
                store.spawn_tokio(
                    cx,
                    async move {
                        gemini_commands::complete_standard_plugin_oauth(
                            pid_wait,
                            login_id,
                            Some(tid_for_done),
                        )
                        .await
                    },
                    move |store, done_res, cx| {
                        if store.active_tool != exp_done {
                            return;
                        }
                        if done_res.status == "ok" {
                            store.std_oauth_waiting = false;
                            store.std_oauth_manual_submitting = false;
                            store.std_oauth_session = None;
                            store.std_oauth_reauth_target = None;
                            store.std_plugin_snapshot = Some(done_res.payload.snapshot);
                            store.tool_entries = commands::list_tools().payload.tools;
                            store.reload_lamplighter_local(cx);
                            store.set_notice(t("重新授权"), done_res.message, "ok", cx);
                        } else if store.std_oauth_manual_submitting {
                            cx.notify();
                        } else if store.std_oauth_session.is_some() {
                            store.std_oauth_waiting = false;
                            store.std_oauth_session = None;
                            store.std_oauth_reauth_target = None;
                            store.set_notice(t("重新授权"), done_res.message, "failed", cx);
                        } else {
                            store.std_oauth_waiting = false;
                            cx.notify();
                        }
                    },
                );
            },
        );
    }

    pub fn cancel_standard_plugin_oauth(&mut self, cx: &mut Context<Self>) {
        if let Some(plugin_id) = self.current_standard_plugin_id() {
            self.tokio_handle.spawn(async move {
                gemini_commands::cancel_standard_plugin_oauth(plugin_id).await;
            });
        }
        self.std_oauth_session = None;
        self.std_oauth_waiting = false;
        self.std_oauth_manual_submitting = false;
        self.std_oauth_reauth_target = None;
        cx.notify();
    }

    pub fn submit_standard_plugin_manual_callback(
        &mut self,
        raw: String,
        cx: &mut Context<Self>,
    ) {
        if raw.trim().is_empty() {
            self.set_notice(
                t("手动回调验证"),
                t("请粘贴回调链接或授权码。"),
                "failed",
                cx,
            );
            return;
        }
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        let target_id = self
            .std_oauth_reauth_target
            .as_ref()
            .map(|(id, _)| id.clone());
        self.std_oauth_waiting = true;
        self.std_oauth_manual_submitting = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::submit_standard_plugin_manual_callback(plugin_id, raw, target_id)
                    .await
            },
            move |store, res, cx| {
                store.std_oauth_manual_submitting = false;
                if res.status == "ok" {
                    store.std_oauth_waiting = false;
                    store.std_oauth_session = None;
                    store.std_oauth_reauth_target = None;
                    if store.active_tool == expected_id {
                        store.std_plugin_snapshot = Some(res.payload.snapshot);
                    }
                    store.tool_entries = commands::list_tools().payload.tools;
                    store.reload_lamplighter_local(cx);
                    store.set_notice(t("账号与配额"), res.message, "ok", cx);
                } else {
                    store.std_oauth_waiting = store.std_oauth_session.is_some();
                    store.set_notice(t("手动回调验证"), res.message, "failed", cx);
                }
            },
        );
    }

    pub fn import_standard_plugin_local_accounts(&mut self, cx: &mut Context<Self>) {
        if self.std_accounts_loading {
            return;
        }
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.std_accounts_loading = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { gemini_commands::import_standard_plugin_local_accounts(plugin_id).await },
            move |store, res, cx| {
                store.std_accounts_loading = false;
                if store.active_tool == expected_id {
                    store.std_plugin_snapshot = Some(res.payload.snapshot);
                }
                store.tool_entries = commands::list_tools().payload.tools;
                store.reload_lamplighter_local(cx);
                store.set_notice(t("扫描本机账号"), res.message, &res.status, cx);
            },
        );
    }

    pub fn import_standard_plugin_tokens_text(
        &mut self,
        raw_text: String,
        cx: &mut Context<Self>,
    ) {
        if self.std_accounts_loading {
            return;
        }
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.std_accounts_loading = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::import_standard_plugin_tokens_text(plugin_id, raw_text).await
            },
            move |store, res, cx| {
                store.std_accounts_loading = false;
                if res.status == "ok" {
                    store.std_import_open = false;
                }
                if store.active_tool == expected_id {
                    store.std_plugin_snapshot = Some(res.payload.snapshot);
                }
                store.tool_entries = commands::list_tools().payload.tools;
                store.reload_lamplighter_local(cx);
                store.set_notice(t("批量导入账号"), res.message, &res.status, cx);
            },
        );
    }

    pub fn open_standard_plugin_export_modal(&mut self, cx: &mut Context<Self>) {
        let all_ids: HashSet<String> = self
            .std_plugin_snapshot
            .as_ref()
            .map(|s| s.accounts.accounts.iter().map(|a| a.id.clone()).collect())
            .unwrap_or_default();
        if all_ids.is_empty() {
            self.set_notice(t("导出账号"), t("暂无可导出的账号。"), "failed", cx);
            return;
        }
        self.std_export_selected_ids = all_ids;
        self.std_export_modal_open = true;
        self.std_export_saving = false;
        cx.notify();
    }

    fn selected_standard_plugin_ids_in_order(&self) -> Vec<String> {
        self.std_plugin_snapshot
            .as_ref()
            .map(|s| {
                s.accounts
                    .accounts
                    .iter()
                    .filter(|a| self.std_export_selected_ids.contains(&a.id))
                    .map(|a| a.id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn copy_selected_standard_plugin_accounts(&mut self, cx: &mut Context<Self>) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let ids = self.selected_standard_plugin_ids_in_order();
        if ids.is_empty() {
            self.set_notice(
                t("导出账号"),
                t("请至少选择一个要导出的账号。"),
                "failed",
                cx,
            );
            return;
        }
        let count = ids.len();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::export_standard_plugin_accounts(plugin_id, Some(ids), None).await
            },
            move |store, res, cx| {
                if res.status == "ok" {
                    store.std_export_modal_open = false;
                    cx.write_to_clipboard(ClipboardItem::new_string(res.payload.json));
                    store.set_notice(
                        t("导出账号"),
                        swivox_backend::i18n::tf(
                            "已复制 {0} 个账号 JSON 到剪贴板。",
                            &[&count.to_string()],
                        ),
                        "ok",
                        cx,
                    );
                } else {
                    store.set_notice(t("导出账号"), res.message, "failed", cx);
                }
            },
        );
    }

    pub fn export_selected_standard_plugin_accounts_to_file(&mut self, cx: &mut Context<Self>) {
        if self.std_export_saving {
            return;
        }
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let ids = self.selected_standard_plugin_ids_in_order();
        if ids.is_empty() {
            self.set_notice(
                t("导出账号"),
                t("请至少选择一个要导出的账号。"),
                "failed",
                cx,
            );
            return;
        }
        let default_name = format!(
            "swivox-{}-accounts-{}.json",
            plugin_id,
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        );
        self.std_export_saving = true;
        cx.notify();

        cx.spawn(async move |weak, cx| {
            let dialog_res = rfd::AsyncFileDialog::new()
                .set_title(t("导出账号"))
                .set_file_name(default_name)
                .add_filter("JSON", &["json"])
                .save_file()
                .await;
            let Some(handle) = dialog_res else {
                let _ = weak.update(cx, |store, cx| {
                    store.std_export_saving = false;
                    cx.notify();
                });
                return;
            };
            let path = handle.path().to_path_buf();
            let _ = weak.update(cx, |store, cx| {
                store.spawn_tokio(
                    cx,
                    async move {
                        gemini_commands::export_standard_plugin_accounts(
                            plugin_id,
                            Some(ids),
                            Some(&path),
                        )
                        .await
                    },
                    |store, res, cx| {
                        store.std_export_saving = false;
                        if res.status == "ok" {
                            store.std_export_modal_open = false;
                        }
                        store.set_notice(t("导出账号"), res.message, &res.status, cx);
                    },
                );
            });
        })
        .detach();
    }

    pub fn switch_standard_plugin_account(
        &mut self,
        account_id: String,
        mode: String,
        cx: &mut Context<Self>,
    ) {
        if self.std_switching_id.is_some() {
            return;
        }
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.std_switching_id = Some(account_id.clone());
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::switch_standard_plugin_account(plugin_id, account_id, mode).await
            },
            move |store, res, cx| {
                store.std_switching_id = None;
                let gemini_session_bound = res
                    .payload
                    .snapshot
                    .detect
                    .health_cards
                    .iter()
                    .find(|c| c.id == "gemini-accounts")
                    .is_some_and(|c| c.status == "ok");
                if store.active_tool == expected_id {
                    store.std_plugin_snapshot = Some(res.payload.snapshot);
                }
                let catalog = plugin_commands::list_provider_plugins().payload;
                store.provider_plugins = catalog.plugins;
                store.tool_entries = catalog.tools_payload.tools;
                store.reload_lamplighter_local(cx);
                if expected_id == "gemini" && res.status == "ok" && !gemini_session_bound {
                    store.start_gemini_readiness_watcher("session_bind", cx);
                }
                store.set_notice(t("切换账号"), res.message, &res.status, cx);
            },
        );
    }

    pub fn refresh_single_standard_plugin_quota(
        &mut self,
        account_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.std_refreshing_id.is_some() {
            return;
        }
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.std_refreshing_id = Some(account_id.clone());
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::refresh_standard_plugin_account_quota(plugin_id, account_id).await
            },
            move |store, res, cx| {
                store.std_refreshing_id = None;
                if store.active_tool == expected_id {
                    store.std_plugin_snapshot = Some(res.payload.snapshot);
                }
                store.reload_lamplighter_local(cx);
                store.set_notice(t("刷新配额"), res.message, &res.status, cx);
            },
        );
    }

    pub fn refresh_all_standard_plugin_quotas(&mut self, cx: &mut Context<Self>) {
        if self.std_accounts_loading {
            return;
        }
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.std_accounts_loading = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move { gemini_commands::refresh_all_standard_plugin_quotas(plugin_id).await },
            move |store, res, cx| {
                store.std_accounts_loading = false;
                if store.active_tool == expected_id {
                    store.std_plugin_snapshot = Some(res.payload.snapshot);
                }
                store.reload_lamplighter_local(cx);
                store.set_notice(t("刷新配额"), res.message, &res.status, cx);
            },
        );
    }

    pub fn save_standard_plugin_account_meta(
        &mut self,
        account_id: String,
        label: String,
        proxy_mode: String,
        proxy_url: String,
        disabled: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::update_standard_plugin_account(
                    plugin_id, account_id, label, proxy_mode, proxy_url, disabled,
                )
                .await
            },
            move |store, res, cx| {
                if res.status == "ok" {
                    store.std_editing_id = None;
                    store.reload_lamplighter_local(cx);
                }
                if store.active_tool == expected_id {
                    store.std_plugin_snapshot = Some(res.payload.snapshot);
                }
                store.set_notice(t("账号设置"), res.message, &res.status, cx);
            },
        );
    }

    pub fn delete_standard_plugin_account(&mut self, account_id: String, cx: &mut Context<Self>) {
        self.std_delete_confirm_id = None;
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::delete_standard_plugin_account(plugin_id, account_id).await
            },
            move |store, res, cx| {
                if store.active_tool == expected_id {
                    store.std_plugin_snapshot = Some(res.payload.snapshot);
                }
                store.tool_entries = commands::list_tools().payload.tools;
                store.reload_lamplighter_local(cx);
                store.set_notice(t("删除账号"), res.message, &res.status, cx);
            },
        );
    }

    pub fn save_standard_plugin_enhance(
        &mut self,
        launch_proxy_mode: String,
        launch_proxy_url: String,
        custom_paths: BTreeMap<String, String>,
        cx: &mut Context<Self>,
    ) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::save_standard_plugin_enhance_settings(
                    plugin_id,
                    launch_proxy_mode,
                    launch_proxy_url,
                    custom_paths,
                )
                .await
            },
            move |store, res, cx| {
                if store.active_tool == expected_id {
                    store.std_plugin_snapshot = Some(res.payload.snapshot);
                }
                store.tool_entries = commands::list_tools().payload.tools;
                let notice_title = Route::GeminiEnhance.title_for_tool(&expected_id);
                store.set_notice(notice_title, res.message, &res.status, cx);
            },
        );
    }

    pub fn start_gemini_readiness_watcher(
        &mut self,
        watch_kind: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.std_gemini_watch_seq = self.std_gemini_watch_seq.wrapping_add(1);
        let seq = self.std_gemini_watch_seq;
        let tokio_handle = self.tokio_handle.clone();
        cx.spawn(async move |weak, cx| {
            for _ in 0..45 {
                cx.background_executor()
                    .timer(Duration::from_secs(4))
                    .await;
                let still_valid = weak
                    .update(cx, |store, _| {
                        store.std_gemini_watch_seq == seq && store.active_tool == "gemini"
                    })
                    .unwrap_or(false);
                if !still_valid {
                    return;
                }
                let (tx, rx) = tokio::sync::oneshot::channel();
                tokio_handle.spawn(async move {
                    let res =
                        gemini_commands::load_standard_plugin_snapshot("gemini".to_string()).await;
                    let _ = tx.send(res);
                });
                let Ok(res) = rx.await else {
                    return;
                };
                if res.status != "ok" {
                    continue;
                }
                let snap = res.payload.snapshot;
                let bridge_card = snap
                    .detect
                    .health_cards
                    .iter()
                    .find(|c| c.id == "gemini-proxy-bridge");
                let acc_card = snap
                    .detect
                    .health_cards
                    .iter()
                    .find(|c| c.id == "gemini-accounts");

                let done_notice: Option<(&'static str, String, &'static str)> = match watch_kind {
                    "install_bridge" => bridge_card
                        .is_some_and(|c| {
                            matches!(c.status.as_str(), "ready" | "running" | "found")
                                || !c.detail.contains("未安装")
                        })
                        .then(|| {
                            (
                                "Gemini 接入就绪",
                                t("已自动检测到 ProxyBridge 安装完成，现在可一键启动免 TUN 透明代理。"),
                                "ok",
                            )
                        }),
                    "await_approval" => bridge_card
                        .is_some_and(|c| c.status == "running")
                        .then(|| {
                            (
                                "Gemini 接入就绪",
                                t("ProxyBridge 系统扩展已授权生效，现在可直接登录 Gemini.app！"),
                                "ok",
                            )
                        }),
                    "session_bind" => {
                        if acc_card.is_some_and(|c| c.status == "ok") {
                            Some((
                                "Gemini 接入就绪",
                                t("已自动捕获并绑定 Gemini.app 客户端登录会话，后续启动与多号切换免登录直达！"),
                                "ok",
                            ))
                        } else if let Some(card) = acc_card
                            && card.status == "warn"
                            && card.detail.contains("不一致")
                        {
                            Some(("Gemini 登录账号不一致", t(&card.detail), "warn"))
                        } else {
                            None
                        }
                    }
                    _ => None,
                };

                let finished = weak
                    .update(cx, |store, cx| {
                        if store.std_gemini_watch_seq != seq || store.active_tool != "gemini" {
                            return true;
                        }
                        store.std_plugin_snapshot = Some(snap);
                        if let Some((title, msg, level)) = done_notice {
                            store.set_notice(t(title), msg, level, cx);
                            true
                        } else {
                            cx.notify();
                            false
                        }
                    })
                    .unwrap_or(true);
                if finished {
                    return;
                }
            }
        })
        .detach();
    }

    pub fn invoke_standard_plugin_custom_action(
        &mut self,
        action_id: String,
        account_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        let action_for_watch = action_id.clone();
        self.std_plugin_launch_pending = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::invoke_standard_plugin_custom_action(
                    plugin_id, action_id, account_id,
                )
                .await
            },
            move |store, res, cx| {
                store.std_plugin_launch_pending = false;
                let watch_kind: Option<&'static str> = if expected_id == "gemini"
                    && res.status == "ok"
                {
                    let bridge_status = res
                        .payload
                        .snapshot
                        .detect
                        .health_cards
                        .iter()
                        .find(|c| c.id == "gemini-proxy-bridge")
                        .map(|c| c.status.as_str());
                    let acc_status = res
                        .payload
                        .snapshot
                        .detect
                        .health_cards
                        .iter()
                        .find(|c| c.id == "gemini-accounts")
                        .map(|c| c.status.as_str());
                    match action_for_watch.as_str() {
                        "install_proxy_bridge" if bridge_status == Some("warn") => {
                            Some("install_bridge")
                        }
                        "start_proxy_bridge" | "open_macos_extension_settings"
                            if bridge_status == Some("warn") =>
                        {
                            Some("await_approval")
                        }
                        "launch_for_session_binding" if acc_status != Some("ok") => {
                            Some("session_bind")
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if store.active_tool == expected_id {
                    store.std_plugin_snapshot = Some(res.payload.snapshot);
                }
                let catalog = plugin_commands::list_provider_plugins().payload;
                store.provider_plugins = catalog.plugins;
                store.tool_entries = catalog.tools_payload.tools;
                if let Some(kind) = watch_kind {
                    store.start_gemini_readiness_watcher(kind, cx);
                }
                store.set_notice(t("扩展操作"), res.message, &res.status, cx);
            },
        );
    }

    pub fn refresh_standard_mcp(&mut self, cx: &mut Context<Self>) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move { gemini_commands::load_standard_plugin_mcp(plugin_id).await },
            move |store, res, cx| {
                if store.active_tool == expected_id {
                    store.std_mcp_snapshot = res.payload.mcp;
                    cx.notify();
                }
            },
        );
    }

    pub fn open_new_standard_mcp_editor(&mut self, cx: &mut Context<Self>) {
        self.std_mcp_editor_seq = self.std_mcp_editor_seq.wrapping_add(1);
        self.std_mcp_editor_seed = Some((
            self.std_mcp_editor_seq,
            StandardMcpServerEntry::default(),
            true,
        ));
        self.std_mcp_editor_open = true;
        cx.notify();
    }

    pub fn open_edit_standard_mcp_editor(
        &mut self,
        entry: StandardMcpServerEntry,
        cx: &mut Context<Self>,
    ) {
        self.std_mcp_editor_seq = self.std_mcp_editor_seq.wrapping_add(1);
        self.std_mcp_editor_seed = Some((self.std_mcp_editor_seq, entry, false));
        self.std_mcp_editor_open = true;
        cx.notify();
    }

    pub fn save_standard_mcp_entry(
        &mut self,
        entry: StandardMcpServerEntry,
        cx: &mut Context<Self>,
    ) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move { gemini_commands::upsert_standard_plugin_mcp(plugin_id, entry).await },
            move |store, res, cx| {
                if res.status == "ok" {
                    store.std_mcp_editor_open = false;
                }
                if store.active_tool == expected_id && res.payload.mcp.is_some() {
                    store.std_mcp_snapshot = res.payload.mcp;
                }
                store.set_notice(t("MCP 服务器"), res.message, &res.status, cx);
            },
        );
    }

    pub fn toggle_standard_mcp_entry(
        &mut self,
        server_id: String,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::toggle_standard_plugin_mcp(plugin_id, server_id, enabled).await
            },
            move |store, res, cx| {
                if store.active_tool == expected_id && res.payload.mcp.is_some() {
                    store.std_mcp_snapshot = res.payload.mcp;
                }
                store.set_notice(t("MCP 服务器"), res.message, &res.status, cx);
            },
        );
    }

    pub fn delete_standard_mcp_entry(&mut self, server_id: String, cx: &mut Context<Self>) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move { gemini_commands::delete_standard_plugin_mcp(plugin_id, server_id).await },
            move |store, res, cx| {
                if store.active_tool == expected_id && res.payload.mcp.is_some() {
                    store.std_mcp_snapshot = res.payload.mcp;
                }
                store.set_notice(t("MCP 服务器"), res.message, &res.status, cx);
            },
        );
    }

    pub fn mount_standard_mcp_preset(&mut self, preset_id: String, cx: &mut Context<Self>) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::install_standard_plugin_mcp_preset(plugin_id, preset_id).await
            },
            move |store, res, cx| {
                if store.active_tool == expected_id && res.payload.mcp.is_some() {
                    store.std_mcp_snapshot = res.payload.mcp;
                }
                store.set_notice(t("MCP 服务器"), res.message, &res.status, cx);
            },
        );
    }

    pub fn import_standard_mcp_json(&mut self, raw_json: String, cx: &mut Context<Self>) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::import_standard_plugin_mcp_json(plugin_id, raw_json).await
            },
            move |store, res, cx| {
                if res.status == "ok" {
                    store.std_mcp_import_open = false;
                }
                if store.active_tool == expected_id && res.payload.mcp.is_some() {
                    store.std_mcp_snapshot = res.payload.mcp;
                }
                store.set_notice(t("导入 MCP JSON"), res.message, &res.status, cx);
            },
        );
    }

    pub fn sync_standard_mcp_tools(
        &mut self,
        server_id: Option<String>,
        restart_client: bool,
        cx: &mut Context<Self>,
    ) {
        if self.std_mcp_syncing {
            return;
        }
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        self.std_mcp_syncing = true;
        cx.notify();
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::sync_standard_plugin_mcp_tools(plugin_id, server_id, restart_client)
                    .await
            },
            move |store, res, cx| {
                store.std_mcp_syncing = false;
                if store.active_tool == expected_id && res.payload.mcp.is_some() {
                    store.std_mcp_snapshot = res.payload.mcp;
                }
                if restart_client && store.active_tool == expected_id {
                    store.refresh_standard_plugin_workspace(cx);
                }
                store.set_notice(t("MCP 服务器"), res.message, &res.status, cx);
                cx.notify();
            },
        );
    }

    pub fn refresh_standard_skills(&mut self, force_remote: bool, cx: &mut Context<Self>) {
        if self.std_skills_loading {
            return;
        }
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.std_skills_loading = true;
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::load_standard_plugin_skills(plugin_id, force_remote).await
            },
            move |store, res, cx| {
                store.std_skills_loading = false;
                if store.active_tool == expected_id {
                    store.std_skills_snapshot = Some(res.payload.skills);
                }
                if force_remote {
                    store.set_notice(t("Skills 技能"), res.message, &res.status, cx);
                } else {
                    cx.notify();
                }
            },
        );
    }

    pub fn install_standard_skill_now(
        &mut self,
        id: String,
        repo_key: String,
        repo_path: String,
        cx: &mut Context<Self>,
    ) {
        if self.std_skills_busy_id.is_some() {
            return;
        }
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.std_skills_busy_id = Some(id.clone());
        cx.notify();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::install_standard_plugin_skill(plugin_id, id, repo_key, repo_path)
                    .await
            },
            move |store, res, cx| {
                store.std_skills_busy_id = None;
                if store.active_tool == expected_id {
                    store.std_skills_snapshot = Some(res.payload.skills);
                }
                store.set_notice(t("Skills 技能"), res.message, &res.status, cx);
            },
        );
    }

    pub fn toggle_standard_skill_now(
        &mut self,
        id: String,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::toggle_standard_plugin_skill(plugin_id, id, enabled).await
            },
            move |store, res, cx| {
                if store.active_tool == expected_id {
                    store.std_skills_snapshot = Some(res.payload.skills);
                }
                store.set_notice(t("Skills 技能"), res.message, &res.status, cx);
            },
        );
    }

    pub fn uninstall_standard_skill_by_id(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move { gemini_commands::uninstall_standard_plugin_skill(plugin_id, id).await },
            move |store, res, cx| {
                if store.active_tool == expected_id {
                    store.std_skills_snapshot = Some(res.payload.skills);
                }
                store.set_notice(t("Skills 技能"), res.message, &res.status, cx);
            },
        );
    }

    pub fn restore_standard_skill_from_backup(
        &mut self,
        backup_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::restore_standard_plugin_skill_backup(plugin_id, backup_id).await
            },
            move |store, res, cx| {
                if store.active_tool == expected_id {
                    store.std_skills_snapshot = Some(res.payload.skills);
                }
                store.set_notice(t("Skills 技能"), res.message, &res.status, cx);
            },
        );
    }

    pub fn delete_standard_skill_backup_by_id(
        &mut self,
        backup_id: String,
        cx: &mut Context<Self>,
    ) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move {
                gemini_commands::delete_standard_plugin_skill_backup(plugin_id, backup_id).await
            },
            move |store, res, cx| {
                if store.active_tool == expected_id {
                    store.std_skills_snapshot = Some(res.payload.skills);
                }
                store.set_notice(t("Skills 技能"), res.message, &res.status, cx);
            },
        );
    }

    pub fn upsert_standard_skill_repo_now(
        &mut self,
        repo: StandardSkillRepoEntry,
        cx: &mut Context<Self>,
    ) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move { gemini_commands::upsert_standard_plugin_skill_repo(plugin_id, repo).await },
            move |store, res, cx| {
                if store.active_tool == expected_id {
                    store.std_skills_snapshot = Some(res.payload.skills);
                }
                store.set_notice(t("Skills 技能"), res.message, &res.status, cx);
            },
        );
    }

    pub fn delete_standard_skill_repo_by_key(&mut self, key: String, cx: &mut Context<Self>) {
        let Some(plugin_id) = self.current_standard_plugin_id() else {
            return;
        };
        let expected_id = plugin_id.clone();
        self.spawn_tokio(
            cx,
            async move { gemini_commands::delete_standard_plugin_skill_repo(plugin_id, key).await },
            move |store, res, cx| {
                if store.active_tool == expected_id {
                    store.std_skills_snapshot = Some(res.payload.skills);
                }
                store.set_notice(t("Skills 技能"), res.message, &res.status, cx);
            },
        );
    }
}

async fn poll_multi_instance_in_tokio(
    target_instance_id: &str,
) -> (MultiPollOutcome, Vec<CodexMultiInstance>) {
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut last_visible = Vec::new();
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(1800)).await;
        let list_res = commands::list_codex_multi_instances().await;
        let all = list_res.payload.instances;
        last_visible = all
            .iter()
            .filter(|i| should_display_multi_instance(i))
            .cloned()
            .collect();
        if let Some(found) = all.iter().find(|i| i.instance_id == target_instance_id) {
            if multi_launch_instance_running(found) {
                return (MultiPollOutcome::Ready, last_visible);
            }
            if multi_launch_instance_failure(found).is_some() {
                return (MultiPollOutcome::Failed, last_visible);
            }
        }
    }
    (MultiPollOutcome::Pending, last_visible)
}
