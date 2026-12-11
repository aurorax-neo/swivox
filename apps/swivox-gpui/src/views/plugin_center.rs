//! Swivox 服务商插件中心（Provider Plugin Center）原生 GPUI 视图。
//!
//! 负责各服务商插件（Codex / Antigravity / Gemini.app）的安装、卸载、开启、关闭与工作区跳转。

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use swivox_backend::i18n::{Language, t, tf};
use swivox_core::plugin_registry::PluginCatalogItem;
use swivox_plugin_api::PluginLifecycleState;

use crate::routes::Route;
use crate::store::AppStore;
use crate::views::panel_card;
use crate::widgets::{AppBadge, AppButton};

const CHATGPT_AGENT_SVG: &[u8] = include_bytes!("../../assets/chatgpt.svg");
const ANTIGRAVITY_AGENT_SVG: &[u8] = include_bytes!("../../assets/antigravity.svg");
const GEMINI_AGENT_SVG: &[u8] = include_bytes!("../../assets/gemini.svg");

fn plugin_brand_icon(plugin_id: &str) -> Icon {
    match plugin_id {
        "codex" => Icon::default().data(CHATGPT_AGENT_SVG),
        "antigravity" => Icon::default().data(ANTIGRAVITY_AGENT_SVG),
        "gemini" => Icon::default().data(GEMINI_AGENT_SVG),
        _ => Icon::new(IconName::Bot),
    }
}

fn render_plugin_card(
    cx: &App,
    item: &PluginCatalogItem,
    lang: Language,
    store: Entity<AppStore>,
) -> Div {
    let id = item.descriptor.id.to_string();
    let name = item.descriptor.name.to_string();
    let summary = if lang == Language::En {
        item.descriptor.summary_en
    } else {
        item.descriptor.summary_zh
    };
    let capabilities: &[&str] = if lang == Language::En {
        item.descriptor.capabilities_en
    } else {
        item.descriptor.capabilities_zh
    };

    let state_badge = match item.state {
        PluginLifecycleState::Enabled => AppBadge::good(t("已安装并开启")),
        PluginLifecycleState::Disabled => AppBadge::warn(t("已安装（已关闭）")),
        PluginLifecycleState::NotInstalled => AppBadge::secondary(t("未安装")),
    };

    let border_col = match item.state {
        PluginLifecycleState::Enabled => cx.theme().primary.opacity(0.45),
        PluginLifecycleState::Disabled => cx.theme().warning.opacity(0.4),
        PluginLifecycleState::NotInstalled => cx.theme().border,
    };

    let host_badge = if item.host_client.found {
        let ver = item
            .host_client
            .version
            .as_deref()
            .map(|v| format!(" v{v}"))
            .unwrap_or_default();
        AppBadge::good(format!("{}{ver}", t("本机已检测")))
    } else {
        AppBadge::outline(t("本机未检测到客户端"))
    };

    let cap_pills: Vec<AnyElement> = capabilities
        .iter()
        .map(|cap| AppBadge::secondary(*cap).into_any_element())
        .collect();

    let platform_label = item.descriptor.supported_platforms.join(" / ");

    let st_install = store.clone();
    let st_open = store.clone();
    let st_enable = store.clone();
    let st_disable = store.clone();
    let st_uninstall = store;

    let id_install = id.clone();
    let id_open = id.clone();
    let id_enable = id.clone();
    let id_disable = id.clone();
    let id_uninstall = id.clone();
    let name_uninstall = name.clone();

    let actions: Vec<AnyElement> = match item.state {
        PluginLifecycleState::NotInstalled => vec![
            AppButton::new(SharedString::from(format!("plugin-install-{id}")))
                .primary()
                .small()
                .icon(IconName::Download)
                .label(t("安装并启用"))
                .on_click(move |_, _, cx| {
                    let pid = id_install.clone();
                    st_install.update(cx, |s, cx| s.install_provider_plugin(pid, cx));
                })
                .into_any_element(),
        ],
        PluginLifecycleState::Enabled => vec![
            AppButton::new(SharedString::from(format!("plugin-open-ws-{id}")))
                .primary()
                .small()
                .icon(IconName::ArrowRight)
                .label(t("进入工作区"))
                .on_click(move |_, _, cx| {
                    let pid = id_open.clone();
                    st_open.update(cx, |s, cx| {
                        s.switch_tool(pid, cx);
                        s.navigate(Route::Overview, cx);
                    });
                })
                .into_any_element(),
            AppButton::new(SharedString::from(format!("plugin-disable-{id}")))
                .secondary()
                .small()
                .icon(IconName::PowerOff)
                .label(t("关闭插件"))
                .on_click(move |_, _, cx| {
                    let pid = id_disable.clone();
                    st_disable.update(cx, |s, cx| s.toggle_provider_plugin(pid, false, cx));
                })
                .into_any_element(),
            AppButton::new(SharedString::from(format!("plugin-uninstall-{id}")))
                .danger()
                .small()
                .icon(IconName::Trash)
                .label(t("卸载插件"))
                .on_click(move |_, _, cx| {
                    let pid = id_uninstall.clone();
                    let pname = name_uninstall.clone();
                    st_uninstall.update(cx, |s, cx| {
                        s.request_uninstall_provider_plugin(pid, pname, cx)
                    });
                })
                .into_any_element(),
        ],
        PluginLifecycleState::Disabled => vec![
            AppButton::new(SharedString::from(format!("plugin-enable-{id}")))
                .primary()
                .small()
                .icon(IconName::Rocket)
                .label(t("开启插件"))
                .on_click(move |_, _, cx| {
                    let pid = id_enable.clone();
                    st_enable.update(cx, |s, cx| s.toggle_provider_plugin(pid, true, cx));
                })
                .into_any_element(),
            AppButton::new(SharedString::from(format!("plugin-uninstall-dis-{id}")))
                .danger()
                .small()
                .icon(IconName::Trash)
                .label(t("卸载插件"))
                .on_click(move |_, _, cx| {
                    let pid = id_uninstall.clone();
                    let pname = name_uninstall.clone();
                    st_uninstall.update(cx, |s, cx| {
                        s.request_uninstall_provider_plugin(pid, pname, cx)
                    });
                })
                .into_any_element(),
        ],
    };

    div()
        .v_flex()
        .w_full()
        .gap_3p5()
        .p_5()
        .rounded(px(12.))
        .bg(cx.theme().background)
        .border_1()
        .border_color(border_col)
        .child(
            div()
                .h_flex()
                .flex_wrap()
                .w_full()
                .items_start()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_3()
                        .flex_1()
                        .min_w(px(220.))
                        .child(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .size(px(42.))
                                .rounded(px(10.))
                                .items_center()
                                .justify_center()
                                .bg(cx.theme().primary.opacity(0.12))
                                .border_1()
                                .border_color(cx.theme().primary.opacity(0.28))
                                .child(
                                    plugin_brand_icon(&id)
                                        .with_size(gpui_kit::component::Size::Size(px(21.)))
                                        .text_color(cx.theme().primary),
                                ),
                        )
                        .child(
                            div()
                                .v_flex()
                                .min_w_0()
                                .gap_1()
                                .child(
                                    div()
                                        .h_flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_base()
                                                .font_semibold()
                                                .text_color(cx.theme().foreground)
                                                .child(name),
                                        )
                                        .child(AppBadge::outline(item.descriptor.vendor))
                                        .child(AppBadge::secondary(format!(
                                            "v{}",
                                            item.descriptor.version
                                        ))),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(format!(
                                            "{}: {platform_label}",
                                            t("支持平台")
                                        )),
                                ),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(host_badge)
                        .when(item.host_client.running || item.runtime.running, |r| {
                            r.child(AppBadge::good(t("运行中")))
                        })
                        .when_some(item.host_client.extra_badge.clone(), |r, extra| {
                            r.child(AppBadge::info(extra))
                        })
                        .child(state_badge),
                ),
        )
        .child(
            div()
                .text_xs()
                .line_height(px(19.))
                .text_color(cx.theme().muted_foreground)
                .child(summary),
        )
        .child(
            div()
                .h_flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .children(cap_pills),
        )
        .when(
            item.host_client.path.is_some() || item.state.is_installed(),
            |card| {
                let mut meta_parts = Vec::new();
                if let Some(ref p) = item.host_client.path {
                    meta_parts.push(format!("App: {p}"));
                }
                if item.state.is_installed() {
                    meta_parts.push(tf(
                        "已保存 {0} 个账号/配置",
                        &[&item.runtime.account_or_profile_count.to_string()],
                    ));
                    if let Some(ref active) = item.runtime.active_label {
                        meta_parts.push(format!("{}: {active}", t("当前")));
                    }
                }
                card.child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded(px(8.))
                        .bg(cx.theme().secondary.opacity(0.28))
                        .border_1()
                        .border_color(cx.theme().border)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(meta_parts.join("  ·  ")),
                )
            },
        )
        .child(
            div()
                .h_flex()
                .flex_wrap()
                .w_full()
                .pt_1()
                .items_center()
                .justify_end()
                .gap_2()
                .children(actions),
        )
}

pub fn render_plugin_center(store: &Entity<AppStore>, cx: &App) -> impl IntoElement {
    let data = store.read(cx);
    let lang = data.prefs.language;
    let plugins = data.provider_plugins.clone();
    let total = plugins.len();
    let enabled_cnt = plugins
        .iter()
        .filter(|p| p.state == PluginLifecycleState::Enabled)
        .count();
    let installed_cnt = plugins.iter().filter(|p| p.state.is_installed()).count();

    let st_refresh = store.clone();
    let st_ll = store.clone();
    let st_cache = store.clone();
    let st_settings = store.clone();

    let cards: Vec<AnyElement> = plugins
        .iter()
        .map(|item| render_plugin_card(cx, item, lang, store.clone()).into_any_element())
        .collect();

    div()
        .v_flex()
        .w_full()
        .gap_4()
        .child(panel_card(
            cx,
            div()
                .h_flex()
                .flex_wrap()
                .w_full()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .v_flex()
                        .flex_1()
                        .min_w(px(240.))
                        .gap_1()
                        .child(
                            div()
                                .h_flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .text_base()
                                        .font_semibold()
                                        .text_color(cx.theme().foreground)
                                        .child(t("Swivox 宿主壳层 · 模块化服务商插件")),
                                )
                                .child(AppBadge::good(tf(
                                    "已开启 {0} / {1}",
                                    &[&enabled_cnt.to_string(), &total.to_string()],
                                )))
                                .child(AppBadge::secondary(tf(
                                    "已安装 {0}",
                                    &[&installed_cnt.to_string()],
                                ))),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(t("未安装或已关闭的服务商插件不会占用左侧应用栏，不会运行后台接管守护，也不会触发点灯人配额轮询与自动点火。")),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(
                            AppButton::new("pc-goto-lamplighter")
                                .outline()
                                .small()
                                .icon(IconName::Bell)
                                .label(t("点灯人监控"))
                                .on_click(move |_, _, cx| {
                                    st_ll.update(cx, |s, cx| s.navigate(Route::Lamplighter, cx));
                                }),
                        )
                        .child(
                            AppButton::new("pc-goto-cache")
                                .outline()
                                .small()
                                .icon(IconName::Trash)
                                .label(t("AI Agent 缓存清理"))
                                .on_click(move |_, _, cx| {
                                    st_cache.update(cx, |s, cx| s.navigate(Route::AgentCache, cx));
                                }),
                        )
                        .child(
                            AppButton::new("pc-goto-settings")
                                .outline()
                                .small()
                                .icon(IconName::Settings)
                                .label(t("代理池与全局设置"))
                                .on_click(move |_, _, cx| {
                                    st_settings.update(cx, |s, cx| s.navigate(Route::Settings, cx));
                                }),
                        )
                        .child(
                            AppButton::new("pc-refresh")
                                .outline()
                                .small_icon()
                                .icon(IconName::RefreshCw)
                                .tooltip(t("刷新状态"))
                                .on_click(move |_, _, cx| {
                                    st_refresh.update(cx, |s, cx| {
                                        s.refresh_provider_plugins_local(cx);
                                    });
                                }),
                        ),
                ),
        ))
        .children(cards)
}
