pub use rusqlite;

pub mod aead;
pub mod aggregate_catalog;
pub mod agent_cache;
pub mod antigravity;
pub mod app_paths;
pub mod assets;
pub mod auto_takeover;
pub mod bridge;
pub mod ccs_import;
pub mod cdp;
pub mod codex_app_state;
pub mod codex_home;
pub mod codex_local_storage;
pub mod codex_sqlite;
pub mod diagnostic_log;
pub mod dictation;
pub mod env_conflicts;
pub mod foreign_reasoning;
pub mod http_client;
pub mod install;
pub mod lamplighter;
pub mod macos_keychain;
#[cfg(target_os = "macos")]
pub mod macos_spawn;
pub mod launcher;
pub mod manager_navigation;
pub mod mcp_config;
pub mod model_catalog;
pub mod model_suffix;
pub mod models;
pub mod native_browser;
pub mod native_browser_connection;
pub mod network_proxies;
pub mod official_login;
pub mod official_accounts;
pub mod packaged_launch;
pub mod paths;
pub mod ports;
// 独立插件市场按需下载安装，不调用原生授权安装流程。
pub mod plugin_installer;
pub mod plugin_market;
pub mod plugin_registry;
pub mod plugin_runner;
pub mod protocol_proxy;
pub mod provider_import;
pub mod proxy;
pub mod relay_config;
pub mod relay_environment;
pub mod relay_headers;
pub mod relay_rotation;
pub mod relay_switch;
pub mod remote_model_catalog;
pub mod remote_control_recovery;
pub mod routes;
pub mod script_market;
pub mod session_share;
pub mod settings;
pub mod skills;
pub mod status;
pub mod stepwise;
pub mod sub2api;
pub mod tools;
pub mod update;
pub mod user_scripts;
pub mod version;
pub mod vision;
pub mod watcher;
pub mod whale;
pub mod whale_full;
// 不加 `#[cfg(windows)]`：模块内部各项已各自标注平台门控，在非 Windows 平台上
// 是一个只含少数无平台依赖项（如 current_process_is_elevated 的桩实现）的空模块。
// 门控在模块级会导致 `if cfg!(windows)` 这类运行时分支在非 Windows 平台找不到符号。
mod windows_integration;

#[cfg(windows)]
pub fn windows_create_no_window() -> u32 {
    windows_integration::CREATE_NO_WINDOW
}

#[cfg(windows)]
pub fn windows_open_url(url: &str) -> anyhow::Result<()> {
    windows_integration::open_url(url)
}

#[cfg(windows)]
pub fn windows_activate_process_window(process_id: u32) -> bool {
    windows_integration::activate_process_window(process_id)
}

#[cfg(windows)]
pub fn windows_process_command_line(process_id: u32) -> Option<String> {
    windows_integration::process_command_line(process_id)
}

#[cfg(windows)]
pub fn windows_enumerate_processes() -> Vec<windows_integration::WindowsProcessInfo> {
    windows_integration::enumerate_processes()
}

#[cfg(windows)]
pub fn windows_read_current_user_string_values(
    subkey: &str,
) -> anyhow::Result<Vec<(String, Option<String>)>> {
    windows_integration::read_current_user_string_values(subkey)
}

#[cfg(windows)]
pub fn windows_delete_current_user_value(subkey: &str, name: &str) -> anyhow::Result<()> {
    windows_integration::delete_current_user_value(subkey, name)
}

/// 解析 Windows 任务栏注册表主题值，判断任务栏是否为浅色背景。
pub fn resolve_windows_taskbar_is_light(
    system_uses_light_theme: Option<u32>,
    color_prevalence: Option<u32>,
) -> bool {
    windows_integration::resolve_windows_taskbar_is_light(system_uses_light_theme, color_prevalence)
}

/// 实时检测当前 Windows 任务栏是否为浅色背景（用于托盘图标深浅色自适应）。
#[cfg(windows)]
pub fn windows_taskbar_uses_light_theme() -> bool {
    windows_integration::taskbar_uses_light_theme()
}
