use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const APP_STATE_DIR: &str = ".swivox";
const SETTINGS_FILE: &str = "settings.json";
const LATEST_STATUS_FILE: &str = "latest-status.json";
const DIAGNOSTIC_LOG_FILE: &str = "swivox.log";
const PENDING_PROVIDER_IMPORT_FILE: &str = "pending-provider-import.json";
const PENDING_SESSION_SHARE_FILE: &str = "pending-session-share.txt";
const PENDING_REMOTE_CONTROL_RECOVERY_FILE: &str = "pending-remote-control-recovery.json";
const SKILLS_STATE_FILE: &str = "skills.json";
const SKILLS_DIR: &str = "skills";
const SKILL_BACKUPS_DIR: &str = "skill-backups";
const PENDING_MANAGER_NAVIGATION_FILE: &str = "pending-manager-navigation.json";
const OFFICIAL_ACCOUNTS_FILE: &str = "official-accounts.json";
const NETWORK_PROXIES_FILE: &str = "network-proxies.json";
const ANTIGRAVITY_STATE_FILE: &str = "antigravity-accounts.json";
const ANTIGRAVITY_DEVICE_BASELINE_FILE: &str = "antigravity-device-original.json";
const ANTIGRAVITY_OAUTH_CLIENTS_CACHE_FILE: &str = "antigravity-oauth-clients.json";
const LAMPLIGHTER_DIR: &str = "lamplighter";
const PLUGINS_DIR: &str = "plugins";
const USER_SCRIPTS_DIR: &str = "user_scripts";
const USER_SCRIPTS_CONFIG_FILE: &str = "user_scripts.json";

/// 显式指定状态目录的环境变量（Windows 多开隔离的必需项）。
pub const STATE_DIR_ENV: &str = "SWIVOX_STATE_DIR";

/// 解析显式状态目录覆盖；未设置或设置为空时返回 `None`。
pub fn state_dir_override_from(value: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let value = value?;
    let text = value.to_string_lossy();
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| PathBuf::from(trimmed))
}

pub fn state_dir_override() -> Option<PathBuf> {
    state_dir_override_from(std::env::var_os(STATE_DIR_ENV).as_deref())
}

/// 返回 Swivox 独立状态根目录（默认 `~/.swivox`，不读取或迁移上游 `codex++` 旧状态目录）。
pub fn default_app_state_dir() -> PathBuf {
    if let Some(state_dir) = state_dir_override() {
        return state_dir;
    }

    if let Some(home_dir) = directories::BaseDirs::new().map(|dirs| dirs.home_dir().to_path_buf()) {
        return home_dir.join(APP_STATE_DIR);
    }

    PathBuf::from(APP_STATE_DIR)
}

pub fn default_settings_path() -> PathBuf {
    if let Some(path) = settings_path_for_tests() {
        return path;
    }
    default_app_state_dir().join(SETTINGS_FILE)
}

pub fn default_latest_status_path() -> PathBuf {
    default_app_state_dir().join(LATEST_STATUS_FILE)
}

pub fn default_diagnostic_log_path() -> PathBuf {
    default_app_state_dir().join(DIAGNOSTIC_LOG_FILE)
}

pub fn default_pending_provider_import_path() -> PathBuf {
    default_app_state_dir().join(PENDING_PROVIDER_IMPORT_FILE)
}

pub fn default_pending_session_share_path() -> PathBuf {
    default_app_state_dir().join(PENDING_SESSION_SHARE_FILE)
}

pub fn default_pending_remote_control_recovery_path() -> PathBuf {
    default_app_state_dir().join(PENDING_REMOTE_CONTROL_RECOVERY_FILE)
}

/// Skills 的「单一事实来源」目录。已安装的 skill 目录都放这里，
/// 启用时再软链到 `$CODEX_HOME/skills/<id>`，停用只删链接、源目录留着。
pub fn default_skills_source_dir() -> PathBuf {
    default_app_state_dir().join(SKILLS_DIR)
}

pub fn default_skills_state_path() -> PathBuf {
    default_app_state_dir().join(SKILLS_STATE_FILE)
}

/// 卸载 skill 时把源目录整体移到这里，方便反悔。不自动轮转删除。
pub fn default_skill_backups_dir() -> PathBuf {
    default_app_state_dir().join(SKILL_BACKUPS_DIR)
}

pub fn default_pending_manager_navigation_path() -> PathBuf {
    default_app_state_dir().join(PENDING_MANAGER_NAVIGATION_FILE)
}

pub fn default_official_accounts_path() -> PathBuf {
    default_app_state_dir().join(OFFICIAL_ACCOUNTS_FILE)
}

/// 全局代理节点池、Swivox 本程序自身代理与各客户端独立隔离代理配置路径（`~/.swivox/network-proxies.json`）。
pub fn default_network_proxies_path() -> PathBuf {
    default_app_state_dir().join(NETWORK_PROXIES_FILE)
}

/// 用户自定义拓展脚本目录（统一收拢在 `~/.swivox/user_scripts`）。
pub fn default_user_scripts_dir() -> PathBuf {
    default_app_state_dir().join(USER_SCRIPTS_DIR)
}

/// 用户拓展脚本开关配置文件路径（统一收拢在 `~/.swivox/user_scripts.json`）。
pub fn default_user_scripts_config_path() -> PathBuf {
    default_app_state_dir().join(USER_SCRIPTS_CONFIG_FILE)
}

/// Antigravity 账号、配额、增强配置与设备指纹持久化路径（`~/.swivox/antigravity-accounts.json`）。
pub fn default_antigravity_state_path() -> PathBuf {
    default_app_state_dir().join(ANTIGRAVITY_STATE_FILE)
}

/// Antigravity 本机原始设备指纹基线备份路径（`~/.swivox/antigravity-device-original.json`）。
pub fn default_antigravity_device_baseline_path() -> PathBuf {
    default_app_state_dir().join(ANTIGRAVITY_DEVICE_BASELINE_FILE)
}

/// 从本机已安装 Antigravity 客户端提取的 OAuth 客户端参数缓存路径（`~/.swivox/antigravity-oauth-clients.json`）。
pub fn default_antigravity_oauth_clients_cache_path() -> PathBuf {
    default_app_state_dir().join(ANTIGRAVITY_OAUTH_CLIENTS_CACHE_FILE)
}

/// Lamplighter（点灯人）状态与额度历史根目录（`~/.swivox/lamplighter`）。
pub fn default_lamplighter_dir() -> PathBuf {
    default_app_state_dir().join(LAMPLIGHTER_DIR)
}

/// 按客户端隔离的 Lamplighter 目录（`~/.swivox/lamplighter/clients/<client_id>`）。
pub fn default_lamplighter_client_dir(client_id: &str) -> PathBuf {
    let safe: String = client_id
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let folder = if safe.is_empty() { "codex" } else { safe.as_str() };
    default_lamplighter_dir().join("clients").join(folder)
}

/// 服务商插件状态与隔离工作区根目录（`~/.swivox/plugins`）。
pub fn default_plugins_dir() -> PathBuf {
    default_app_state_dir().join(PLUGINS_DIR)
}

/// 服务商插件生命周期注册表路径（`~/.swivox/plugins/registry.json`）。
pub fn default_plugin_registry_path() -> PathBuf {
    default_plugins_dir().join("registry.json")
}

/// 自定义与官方插件仓库索引源配置路径（`~/.swivox/plugins/sources.json`）。
pub fn default_plugin_sources_path() -> PathBuf {
    default_plugins_dir().join("sources.json")
}

/// 合并远程插件目录离线缓存路径（`~/.swivox/plugins/catalog-cache.json`）。
pub fn default_plugin_catalog_cache_path() -> PathBuf {
    default_plugins_dir().join("catalog-cache.json")
}

/// 已下载安装的独立插件程序包根目录（`~/.swivox/plugins/installed`）。
pub fn default_plugins_installed_dir() -> PathBuf {
    default_plugins_dir().join("installed")
}

/// 指定插件的代码与资源安装目录（`~/.swivox/plugins/installed/<plugin_id>`）。
pub fn default_plugin_installed_dir(plugin_id: &str) -> PathBuf {
    let safe: String = plugin_id
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let folder = if safe.is_empty() { "unknown" } else { safe.as_str() };
    default_plugins_installed_dir().join(folder)
}

/// 插件升级回退备份根目录（`~/.swivox/plugins/rollback`，每个插件保留最近 1 个上一可用版本）。
pub fn default_plugins_rollback_dir() -> PathBuf {
    default_plugins_dir().join("rollback")
}

/// 指定插件的上一版本回退目录（`~/.swivox/plugins/rollback/<plugin_id>`）。
pub fn default_plugin_rollback_dir(plugin_id: &str) -> PathBuf {
    let safe: String = plugin_id
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let folder = if safe.is_empty() { "unknown" } else { safe.as_str() };
    default_plugins_rollback_dir().join(folder)
}

/// 插件持久化用户数据根目录（`~/.swivox/plugins/data`，升级与默认卸载均保留）。
pub fn default_plugins_data_dir() -> PathBuf {
    default_plugins_dir().join("data")
}

/// 指定插件的持久化用户数据目录（`~/.swivox/plugins/data/<plugin_id>`）。
pub fn default_plugin_data_dir(plugin_id: &str) -> PathBuf {
    let safe: String = plugin_id
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let folder = if safe.is_empty() { "unknown" } else { safe.as_str() };
    default_plugins_data_dir().join(folder)
}

/// 插件子进程 `stderr` 诊断日志路径（`~/.swivox/logs/plugin-<plugin_id>.log`）。
pub fn default_plugin_log_path(plugin_id: &str) -> PathBuf {
    let safe: String = plugin_id
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let name = if safe.is_empty() { "unknown" } else { safe.as_str() };
    default_app_state_dir()
        .join("logs")
        .join(format!("plugin-{name}.log"))
}

/// 指定服务商插件的独立工作区目录（`~/.swivox/plugins/<plugin_id>`）。
pub fn default_plugin_workspace_dir(plugin_id: &str) -> PathBuf {
    let safe: String = plugin_id
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let folder = if safe.is_empty() { "unknown" } else { safe.as_str() };
    default_plugins_dir().join(folder)
}

/// Gemini 服务商插件账号与设置持久化路径（`~/.swivox/plugins/gemini/accounts.json`）。
pub fn default_gemini_plugin_accounts_path() -> PathBuf {
    default_plugin_workspace_dir("gemini").join("accounts.json")
}

/// 用户本机 `~/.gemini` 目录（供 `/Applications/Gemini.app` 内置 `Helpers/agy` Code Mode 共享凭据、MCP 与 Skills）。
pub fn default_user_dot_gemini_dir() -> PathBuf {
    if let Some(home) = directories::BaseDirs::new().map(|d| d.home_dir().to_path_buf()) {
        return home.join(".gemini");
    }
    PathBuf::from(".gemini")
}

fn settings_path_for_tests() -> Option<PathBuf> {
    SETTINGS_PATH_FOR_TESTS
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|path| path.clone())
}

static SETTINGS_PATH_FOR_TESTS: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

#[cfg(test)]
static SETTINGS_PATH_TEST_GUARD: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

#[cfg(test)]
pub(crate) fn settings_path_test_guard() -> tokio::sync::MutexGuard<'static, ()> {
    SETTINGS_PATH_TEST_GUARD
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .blocking_lock()
}

#[cfg(test)]
pub(crate) async fn settings_path_test_guard_async() -> tokio::sync::MutexGuard<'static, ()> {
    SETTINGS_PATH_TEST_GUARD
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

pub fn set_settings_path_for_tests(path: Option<PathBuf>) -> Option<PathBuf> {
    SETTINGS_PATH_FOR_TESTS
        .get_or_init(|| Mutex::new(None))
        .lock()
        .ok()
        .and_then(|mut current| std::mem::replace(&mut *current, path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_settings_path_uses_app_state_directory() {
        let _guard = settings_path_test_guard();
        let path = default_settings_path();

        assert!(path.ends_with(".swivox/settings.json"));
    }

    #[test]
    fn default_latest_status_path_uses_app_state_directory() {
        let _guard = settings_path_test_guard();
        let path = default_latest_status_path();

        assert!(path.ends_with(".swivox/latest-status.json"));
    }

    #[test]
    fn default_diagnostic_log_path_uses_app_state_directory() {
        let _guard = settings_path_test_guard();
        let path = default_diagnostic_log_path();

        assert!(path.ends_with(".swivox/swivox.log"));
    }

    #[test]
    fn default_pending_provider_import_path_uses_app_state_directory() {
        let _guard = settings_path_test_guard();
        let path = default_pending_provider_import_path();

        assert!(path.ends_with(".swivox/pending-provider-import.json"));
    }

    #[test]
    fn default_pending_session_share_path_uses_app_state_directory() {
        let _guard = settings_path_test_guard();
        let path = default_pending_session_share_path();

        assert!(path.ends_with(".swivox/pending-session-share.txt"));
    }

    #[test]
    fn default_pending_remote_control_recovery_path_uses_app_state_directory() {
        let _guard = settings_path_test_guard();
        let path = default_pending_remote_control_recovery_path();

        assert!(path.ends_with(".swivox/pending-remote-control-recovery.json"));
    }

    #[test]
    fn default_pending_manager_navigation_path_uses_app_state_directory() {
        let _guard = settings_path_test_guard();
        let path = default_pending_manager_navigation_path();

        assert!(path.ends_with(".swivox/pending-manager-navigation.json"));
    }

    #[test]
    fn state_dir_override_accepts_non_empty_paths_only() {
        assert_eq!(
            state_dir_override_from(Some(std::ffi::OsStr::new("/tmp/instance-state"))),
            Some(PathBuf::from("/tmp/instance-state"))
        );
        assert_eq!(
            state_dir_override_from(Some(std::ffi::OsStr::new("  /tmp/padded  "))),
            Some(PathBuf::from("/tmp/padded"))
        );
        assert_eq!(
            state_dir_override_from(Some(std::ffi::OsStr::new(""))),
            None
        );
        assert_eq!(
            state_dir_override_from(Some(std::ffi::OsStr::new("   "))),
            None
        );
        assert_eq!(state_dir_override_from(None), None);
    }

    #[test]
    fn default_app_state_dir_honours_explicit_override() {
        let _guard = settings_path_test_guard();
        let scope = StateDirEnvScope::set("/tmp/swivox-instance-state");

        assert_eq!(
            default_app_state_dir(),
            PathBuf::from("/tmp/swivox-instance-state")
        );

        drop(scope);
        assert!(default_app_state_dir().ends_with(".swivox"));
    }

    #[test]
    fn user_scripts_paths_live_inside_app_state_directory() {
        let _guard = settings_path_test_guard();
        let scope = StateDirEnvScope::set("/tmp/swivox-isolated-state");

        assert_eq!(
            default_user_scripts_dir(),
            PathBuf::from("/tmp/swivox-isolated-state/user_scripts")
        );
        assert_eq!(
            default_user_scripts_config_path(),
            PathBuf::from("/tmp/swivox-isolated-state/user_scripts.json")
        );

        drop(scope);
        assert!(default_user_scripts_dir().ends_with(".swivox/user_scripts"));
        assert!(default_user_scripts_config_path().ends_with(".swivox/user_scripts.json"));
    }

    struct StateDirEnvScope {
        previous: Option<std::ffi::OsString>,
    }

    impl StateDirEnvScope {
        fn set(value: &str) -> Self {
            let previous = std::env::var_os(STATE_DIR_ENV);
            unsafe { std::env::set_var(STATE_DIR_ENV, value) };
            Self { previous }
        }
    }

    impl Drop for StateDirEnvScope {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(previous) => unsafe { std::env::set_var(STATE_DIR_ENV, previous) },
                None => unsafe { std::env::remove_var(STATE_DIR_ENV) },
            }
        }
    }
}
