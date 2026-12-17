use gpui_kit::assets::IconName;
use swivox_backend::i18n::{t, tf};
use swivox_core::manager_navigation::ManagerNavigationIntent;
use swivox_core::plugin_registry::installed_plugin_manifest;
use swivox_plugin_api::{PluginPackageManifest, PluginUiMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Route {
    PluginCenter,
    Overview,
    OfficialAccounts,
    Relay,
    MultiLaunch,
    RelayEnvironment,
    /// 通用标准服务商插件（`uiMode == "standard"`：Antigravity / Gemini / 第三方插件）账号与配额页
    GeminiAccounts,
    /// 通用标准服务商插件启动路径、免 TUN 隔离代理与自定义扩展卡片（如设备指纹）页
    GeminiEnhance,
    /// 通用标准服务商插件 MCP 服务器页
    GeminiMcp,
    /// 通用标准服务商插件 Skills 技能页
    GeminiSkills,
    Lamplighter,
    Sessions,
    Context,
    Skills,
    UserScripts,
    Enhance,
    PluginMarket,
    AgentCache,
    Maintenance,
    About,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionPlacement {
    Top,
    Bottom,
}

pub struct RouteSpec {
    pub id: Route,
    pub tool: Option<&'static str>,
}

pub const ALL_ROUTES: &[RouteSpec] = &[
    RouteSpec { id: Route::PluginCenter, tool: None },
    RouteSpec { id: Route::Overview, tool: None },
    RouteSpec { id: Route::OfficialAccounts, tool: Some("codex") },
    RouteSpec { id: Route::Relay, tool: Some("codex") },
    RouteSpec { id: Route::MultiLaunch, tool: Some("codex") },
    RouteSpec { id: Route::GeminiAccounts, tool: None },
    RouteSpec { id: Route::GeminiEnhance, tool: None },
    RouteSpec { id: Route::GeminiMcp, tool: None },
    RouteSpec { id: Route::GeminiSkills, tool: None },
    RouteSpec { id: Route::Lamplighter, tool: None },
    RouteSpec { id: Route::Sessions, tool: Some("codex") },
    RouteSpec { id: Route::Context, tool: Some("codex") },
    RouteSpec { id: Route::Skills, tool: Some("codex") },
    RouteSpec { id: Route::UserScripts, tool: Some("codex") },
    RouteSpec { id: Route::Enhance, tool: Some("codex") },
    RouteSpec { id: Route::PluginMarket, tool: Some("codex") },
    RouteSpec { id: Route::AgentCache, tool: None },
    RouteSpec { id: Route::Maintenance, tool: Some("codex") },
    RouteSpec { id: Route::About, tool: None },
    RouteSpec { id: Route::Settings, tool: None },
    RouteSpec { id: Route::RelayEnvironment, tool: Some("codex") },
];

pub const GLOBAL_NAVIGATION_ROUTES: &[Route] = &[
    Route::Lamplighter,
    Route::AgentCache,
    Route::About,
    Route::Settings,
];

pub struct NavSection {
    pub label_zh: &'static str,
    pub routes: &'static [Route],
    pub placement: SectionPlacement,
}

pub const NAVIGATION_SECTIONS: &[NavSection] = &[
    NavSection {
        label_zh: "工作区",
        routes: &[
            Route::Overview,
            Route::OfficialAccounts,
            Route::Relay,
            Route::MultiLaunch,
            Route::GeminiAccounts,
        ],
        placement: SectionPlacement::Top,
    },
    NavSection {
        label_zh: "全局管理",
        routes: &[
            Route::Context,
            Route::Skills,
            Route::Sessions,
            Route::GeminiMcp,
            Route::GeminiSkills,
        ],
        placement: SectionPlacement::Top,
    },
    NavSection {
        label_zh: "扩展",
        routes: &[
            Route::UserScripts,
            Route::Enhance,
            Route::GeminiEnhance,
            Route::PluginMarket,
        ],
        placement: SectionPlacement::Top,
    },
    NavSection {
        label_zh: "系统",
        routes: &[Route::Maintenance],
        placement: SectionPlacement::Bottom,
    },
];

impl Route {
    pub fn is_global(self) -> bool {
        self == Route::PluginCenter || GLOBAL_NAVIGATION_ROUTES.contains(&self)
    }

    pub fn required_tool(self) -> Option<&'static str> {
        ALL_ROUTES
            .iter()
            .find(|spec| spec.id == self)
            .and_then(|spec| spec.tool)
    }

    /// 依据已安装插件的 `PluginPackageManifest` 动态判定当前工作区子路由可见性（支持官方与任意第三方插件）。
    pub fn visible_for_manifest(
        self,
        active_tool: &str,
        manifest: Option<&PluginPackageManifest>,
    ) -> bool {
        if self.is_global() || self == Route::Overview {
            return true;
        }
        let is_codex_native = manifest
            .map(|m| m.ui_mode == PluginUiMode::CodexNative)
            .unwrap_or(active_tool == "codex");

        match self {
            Route::OfficialAccounts
            | Route::Relay
            | Route::MultiLaunch
            | Route::RelayEnvironment
            | Route::Sessions
            | Route::Context
            | Route::Skills
            | Route::UserScripts
            | Route::Enhance
            | Route::PluginMarket
            | Route::Maintenance => is_codex_native,

            Route::GeminiAccounts => {
                if is_codex_native || active_tool.is_empty() {
                    return false;
                }
                match manifest {
                    Some(m) => m.features.accounts.is_some(),
                    None => true,
                }
            }
            Route::GeminiEnhance => {
                if is_codex_native || active_tool.is_empty() {
                    return false;
                }
                match manifest {
                    Some(m) => {
                        !m.features.launch_targets.is_empty() || !m.features.proxy_slots.is_empty()
                    }
                    None => true,
                }
            }
            Route::GeminiMcp => {
                if is_codex_native || active_tool.is_empty() {
                    return false;
                }
                match manifest {
                    Some(m) => m.features.mcp,
                    None => active_tool == "gemini",
                }
            }
            Route::GeminiSkills => {
                if is_codex_native || active_tool.is_empty() {
                    return false;
                }
                match manifest {
                    Some(m) => m.features.skills,
                    None => active_tool == "gemini",
                }
            }
            Route::PluginCenter
            | Route::Overview
            | Route::Lamplighter
            | Route::AgentCache
            | Route::About
            | Route::Settings => true,
        }
    }

    pub fn visible_for_tool(self, active_tool: &str) -> bool {
        let manifest = installed_plugin_manifest(active_tool);
        self.visible_for_manifest(active_tool, manifest.as_ref())
    }

    pub fn icon(self) -> IconName {
        match self {
            Route::PluginCenter => IconName::LayoutGrid,
            Route::Overview => IconName::LayoutDashboard,
            Route::OfficialAccounts => IconName::Users,
            Route::Relay => IconName::KeyRound,
            Route::MultiLaunch => IconName::Layers,
            Route::RelayEnvironment => IconName::ShieldCheck,
            Route::GeminiAccounts => IconName::Users,
            Route::GeminiEnhance => IconName::Hammer,
            Route::GeminiMcp => IconName::Network,
            Route::GeminiSkills => IconName::BookOpen,
            Route::Lamplighter => IconName::Bell,
            Route::Sessions => IconName::MessageCircle,
            Route::Context => IconName::Network,
            Route::Skills => IconName::BookOpen,
            Route::UserScripts => IconName::FileCode,
            Route::Enhance => IconName::Hammer,
            Route::PluginMarket => IconName::Store,
            Route::AgentCache => IconName::Trash,
            Route::Maintenance => IconName::Wrench,
            Route::About => IconName::Info,
            Route::Settings => IconName::Settings,
        }
    }

    pub fn title(self) -> String {
        match self {
            Route::PluginCenter => t("插件中心"),
            Route::Overview => t("概览"),
            Route::OfficialAccounts => t("官方账号"),
            Route::Relay => t("供应商配置"),
            Route::MultiLaunch => t("Codex多开"),
            Route::RelayEnvironment => t("中转站环境配置检测"),
            Route::GeminiAccounts => t("账号与配额"),
            Route::GeminiEnhance => t("客户端增强"),
            Route::GeminiMcp => "MCP".to_string(),
            Route::GeminiSkills => "Skills".to_string(),
            Route::Lamplighter => t("点灯人监控"),
            Route::Sessions => t("会话管理"),
            Route::Context => "MCP".to_string(),
            Route::Skills => "Skills".to_string(),
            Route::UserScripts => t("拓展"),
            Route::Enhance => t("Codex增强"),
            Route::PluginMarket => t("Codex 插件市场"),
            Route::AgentCache => t("AI Agent 缓存清理"),
            Route::Maintenance => t("安装维护"),
            Route::About => t("关于"),
            Route::Settings => t("设置"),
        }
    }

    /// 结合当前激活插件返回路由标题（将标准插件的增强页统一对齐为与「Codex增强」一致的「<服务商> 增强」命名）。
    pub fn title_for_tool(self, active_tool: &str) -> String {
        if self == Route::GeminiEnhance {
            let trimmed = active_tool.trim();
            return match trimmed {
                "antigravity" => t("Antigravity 增强"),
                "gemini" => t("Gemini 增强"),
                "" => t("客户端增强"),
                other => {
                    let display_name = installed_plugin_manifest(other)
                        .map(|m| m.name)
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| other.to_string());
                    tf("{0} 增强", &[&display_name])
                }
            };
        }
        self.title()
    }

    pub fn subtitle(self) -> String {
        match self {
            Route::PluginCenter => {
                t("按需安装、检查更新与管理官方及第三方服务商插件")
            }
            Route::Overview => t("检查问题、启动与快速修复"),
            Route::Relay => t("管理 API 供应商、协议、Key 与配置文件"),
            Route::OfficialAccounts => {
                t("管理多 ChatGPT 官方账号 OAuth 登录、切换、配额查询与供应商绑定")
            }
            Route::MultiLaunch => t("为不同供应商启动相互隔离的 Codex 实例"),
            Route::RelayEnvironment => t("排查可能干扰中转站配置的本机环境"),
            Route::GeminiAccounts => {
                t("管理当前服务商插件的多账号 OAuth 授权、实时窗口配额、一键切号与多选导出")
            }
            Route::GeminiEnhance => {
                t("管理客户端安装路径、免 TUN 进程级隔离代理及插件专属安全增强")
            }
            Route::GeminiMcp => t("可视化管理当前客户端的 MCP Server 配置与内置预设一键挂载"),
            Route::GeminiSkills => t("管理当前客户端的 Skills 技能仓库安装、启停与本地备份恢复"),
            Route::Lamplighter => {
                t("全局监控所有已开启服务商插件（官方与第三方）账号的 5 小时与 7 天额度、窗口重置自动点火与推送")
            }
            Route::Sessions => t("查看、删除和修复 Codex 本地会话"),
            Route::Context => t("独立管理 MCP 服务器与插件"),
            Route::Skills => t("从 GitHub 仓库安装 Skill 到 Codex"),
            Route::Enhance => t("管理常用功能、语音输入与下一步建议。"),
            Route::UserScripts => t("内置和用户自定义拓展清单"),
            Route::PluginMarket => t("检索插件，按需下载并安装到 Codex"),
            Route::AgentCache => {
                t("扫描已安装服务商插件与 Swivox 的已知缓存目录，由你选择清理项目。")
            }
            Route::Maintenance => t("快捷方式修复、官方客户端接管与应用路径"),
            Route::About => t("版本信息、项目链接、GitHub Release 更新、日志与诊断"),
            Route::Settings => t("界面主题、语言偏好、开机自启与托盘、代理节点列表"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusTone {
    Good,
    Warn,
    Bad,
}

pub fn status_tone(status: &str) -> StatusTone {
    if matches!(
        status,
        "found"
            | "installed"
            | "ok"
            | "running"
            | "running_degraded"
            | "connected"
            | "ready"
            | "compatible"
            | "good"
            | "info"
    ) {
        StatusTone::Good
    } else if matches!(status, "failed" | "missing" | "bad") {
        StatusTone::Bad
    } else {
        StatusTone::Warn
    }
}

pub fn status_label(status: &str) -> String {
    match status {
        "found" => t("已找到"),
        "missing" => t("缺失"),
        "installed" => t("已安装"),
        "ok" => t("正常"),
        "running" => t("运行中"),
        "running_degraded" => t("运行中（增强等待中）"),
        "degraded" => t("已降级"),
        "starting" => t("启动中"),
        "failed" => t("失败"),
        "archived" => t("已归档"),
        "accepted" => t("已受理"),
        "not_checked" => t("未检查"),
        "not_implemented" => t("未实现"),
        "unsupported" => t("不支持"),
        "compatible" | "ready" => t("已就绪"),
        "watching" => t("监听中"),
        "paused" => t("已暂停"),
        "disabled" => t("已禁用"),
        "stopped" => t("未运行"),
        "connected" => t("已连接"),
        "disconnected" => t("未连接"),
        "unknown" => t("未知"),
        other => other.to_string(),
    }
}

pub fn destination_from_navigation_intent(intent: &ManagerNavigationIntent) -> Route {
    if intent.page == "pluginCenter" {
        return Route::PluginCenter;
    }
    if intent.page == "pluginMarket" {
        return Route::PluginMarket;
    }
    if intent.section.is_some() || intent.page == "enhance" {
        return Route::Enhance;
    }
    Route::Settings
}

pub fn tool_tooltip(
    name: &str,
    home_dir: &str,
    switchable: bool,
    relay_count: usize,
    running: bool,
) -> String {
    let dir = if home_dir.is_empty() {
        t("未配置目录")
    } else {
        home_dir.to_string()
    };
    let base = if switchable {
        tf(
            "{0}｜{1}｜{2} 个账号/配置",
            &[name, &dir, &relay_count.to_string()],
        )
    } else {
        tf("{0}｜{1}｜供应商配置尚未接入", &[name, &dir])
    };
    if running {
        format!("{base}｜{}", t("运行中"))
    } else {
        base
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use swivox_backend::i18n::{Language, set_language};
    use swivox_plugin_api::{PluginAccountsFeatureSpec, PluginFeaturesSpec, PluginLaunchTargetSpec};

    #[test]
    fn route_visibility_filters_codex_and_standard_plugin_manifests_dynamically() {
        assert_eq!(ALL_ROUTES.len(), 21);
        assert!(Route::PluginCenter.is_global());
        assert!(Route::Lamplighter.is_global());

        let third_party_manifest = PluginPackageManifest {
            api_version: 1,
            id: "cursor-3p".to_string(),
            name: "Cursor".to_string(),
            vendor: "Community".to_string(),
            version: "1.0.0".to_string(),
            min_host_version: None,
            max_host_version: None,
            release_tag: None,
            released_at: None,
            changelog_zh: None,
            changelog_en: None,
            icon: None,
            entrypoint: [("any".to_string(), "bin/cursor".to_string())]
                .into_iter()
                .collect(),
            summary_zh: String::new(),
            summary_en: String::new(),
            capabilities_zh: Vec::new(),
            capabilities_en: Vec::new(),
            supported_platforms: vec!["macOS".to_string()],
            ui_mode: PluginUiMode::Standard,
            features: PluginFeaturesSpec {
                accounts: Some(PluginAccountsFeatureSpec::default()),
                launch_targets: vec![PluginLaunchTargetSpec {
                    key: "main".to_string(),
                    label_zh: "Cursor".to_string(),
                    label_en: "Cursor".to_string(),
                    custom_path_placeholder: String::new(),
                }],
                proxy_slots: Vec::new(),
                mcp: true,
                skills: false,
                lamplighter: None,
            },
        };

        assert!(Route::Overview.visible_for_manifest("cursor-3p", Some(&third_party_manifest)));
        assert!(Route::GeminiAccounts.visible_for_manifest("cursor-3p", Some(&third_party_manifest)));
        assert!(Route::GeminiEnhance.visible_for_manifest("cursor-3p", Some(&third_party_manifest)));
        assert!(Route::GeminiMcp.visible_for_manifest("cursor-3p", Some(&third_party_manifest)));
        assert!(!Route::GeminiSkills.visible_for_manifest("cursor-3p", Some(&third_party_manifest)));
        assert!(!Route::Relay.visible_for_manifest("cursor-3p", Some(&third_party_manifest)));
        assert!(Route::Relay.visible_for_manifest("codex", None));
        assert!(!Route::GeminiAccounts.visible_for_manifest("codex", None));
    }

    static LANG_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn route_titles_and_status_labels_translate_cleanly_in_english() {
        let _guard = LANG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_language(Language::En);
        assert_eq!(Route::Overview.title(), "Overview");
        assert_eq!(Route::PluginCenter.title(), "Plugin Center");
        assert_eq!(Route::GeminiEnhance.title_for_tool("antigravity"), "Antigravity Enhance");
        assert_eq!(Route::GeminiEnhance.title_for_tool("gemini"), "Gemini Enhance");
        assert_eq!(status_label("running"), "Running");
        assert_eq!(status_label("stopped"), "Not running");
        set_language(Language::Zh);
        assert_eq!(Route::Overview.title(), "概览");
        assert_eq!(Route::PluginCenter.title(), "插件中心");
        assert_eq!(Route::GeminiEnhance.title_for_tool("antigravity"), "Antigravity 增强");
        assert_eq!(Route::GeminiEnhance.title_for_tool("gemini"), "Gemini 增强");
        assert!(NAVIGATION_SECTIONS
            .iter()
            .find(|s| s.label_zh == "扩展")
            .is_some_and(|s| s.routes.contains(&Route::Enhance) && s.routes.contains(&Route::GeminiEnhance)));
        assert_eq!(status_label("running"), "运行中");
        assert_eq!(status_tone("ready"), StatusTone::Good);
        assert_eq!(status_tone("compatible"), StatusTone::Good);
        assert_eq!(status_tone("not_checked"), StatusTone::Warn);
    }

    #[test]
    fn manager_navigation_intent_maps_to_expected_route() {
        let center = ManagerNavigationIntent {
            page: "pluginCenter".to_string(),
            section: None,
        };
        assert_eq!(destination_from_navigation_intent(&center), Route::PluginCenter);

        let market = ManagerNavigationIntent {
            page: "pluginMarket".to_string(),
            section: None,
        };
        assert_eq!(destination_from_navigation_intent(&market), Route::PluginMarket);

        let stepwise = ManagerNavigationIntent {
            page: "settings".to_string(),
            section: Some("stepwise".to_string()),
        };
        assert_eq!(destination_from_navigation_intent(&stepwise), Route::Enhance);
    }

    #[test]
    fn plugin_center_title_lamplighter_global_route_and_host_decoupling_invariants() {
        let _guard = LANG_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_language(Language::Zh);
        assert_eq!(Route::PluginCenter.title(), "插件中心");
        assert!(Route::Lamplighter.is_global());
        assert!(GLOBAL_NAVIGATION_ROUTES.contains(&Route::Lamplighter));
        for section in NAVIGATION_SECTIONS {
            assert!(
                !section.routes.contains(&Route::Lamplighter),
                "Route::Lamplighter must not be inside workspace section {}",
                section.label_zh
            );
        }
        set_language(Language::En);
        assert_eq!(Route::PluginCenter.title(), "Plugin Center");
        set_language(Language::Zh);

        let gpui_manifest = include_str!("../Cargo.toml");
        let backend_manifest = include_str!("../../../crates/swivox-backend/Cargo.toml");
        for forbidden in [
            "swivox-plugin-codex",
            "swivox-plugin-antigravity",
            "swivox-plugin-gemini",
        ] {
            assert!(
                !gpui_manifest.contains(forbidden),
                "swivox-gpui Cargo.toml must not bundle {forbidden}"
            );
            assert!(
                !backend_manifest.contains(forbidden),
                "swivox-backend Cargo.toml must not bundle {forbidden}"
            );
        }
    }
}
