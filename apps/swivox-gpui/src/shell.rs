use swivox_backend::i18n::{Language, t, tf};
use swivox_backend::phase2_rules::format_plan_display_name;
use swivox_backend::phase5_rules::format_bytes_human;
use swivox_backend::ui_prefs::UiThemeMode;
use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::Input;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::routes::{
    GLOBAL_NAVIGATION_ROUTES, NAVIGATION_SECTIONS, Route, SectionPlacement, StatusTone,
    status_label, status_tone, tool_tooltip,
};
use crate::store::{AppStore, PendingActionConfirm};
use crate::views;
use crate::views::enhance::EnhanceView;
use crate::views::gemini_accounts::GeminiAccountsView;
use crate::views::gemini_enhance::GeminiEnhanceView;
use crate::views::gemini_mcp::GeminiMcpView;
use crate::views::gemini_skills::GeminiSkillsView;
use crate::views::lamplighter::LamplighterView;
use crate::views::maintenance::MaintenanceView;
use crate::views::mcp::McpView;
use crate::views::official_accounts::OfficialAccountsView;
use crate::views::plugin_center::PluginCenterView;
use crate::views::plugin_market::PluginMarketView;
use crate::views::relay::RelayView;
use crate::views::sessions::SessionsView;
use crate::views::settings::SettingsView;
use crate::views::skills::SkillsView;
use crate::widgets::{AppBadge, AppButton};

pub struct ManagerShell {
    store: Entity<AppStore>,
    last_lang: Language,
    plugin_center_view: Entity<PluginCenterView>,
    official_accounts_view: Entity<OfficialAccountsView>,
    gemini_accounts_view: Entity<GeminiAccountsView>,
    gemini_enhance_view: Entity<GeminiEnhanceView>,
    gemini_mcp_view: Entity<GeminiMcpView>,
    gemini_skills_view: Entity<GeminiSkillsView>,
    lamplighter_view: Entity<LamplighterView>,
    relay_view: Entity<RelayView>,
    mcp_view: Entity<McpView>,
    skills_view: Entity<SkillsView>,
    sessions_view: Entity<SessionsView>,
    enhance_view: Entity<EnhanceView>,
    plugin_market_view: Entity<PluginMarketView>,
    maintenance_view: Entity<MaintenanceView>,
    settings_view: Entity<SettingsView>,
}

impl ManagerShell {
    pub fn new(store: Entity<AppStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial_lang = store.read(cx).prefs.language;
        let plugin_center_view = cx.new(|cx| PluginCenterView::new(store.clone(), window, cx));
        let official_accounts_view =
            cx.new(|cx| OfficialAccountsView::new(store.clone(), window, cx));
        let gemini_accounts_view =
            cx.new(|cx| GeminiAccountsView::new(store.clone(), window, cx));
        let gemini_enhance_view =
            cx.new(|cx| GeminiEnhanceView::new(store.clone(), window, cx));
        let gemini_mcp_view = cx.new(|cx| GeminiMcpView::new(store.clone(), window, cx));
        let gemini_skills_view = cx.new(|cx| GeminiSkillsView::new(store.clone(), window, cx));
        let lamplighter_view = cx.new(|cx| LamplighterView::new(store.clone(), window, cx));
        let relay_view = cx.new(|cx| RelayView::new(store.clone(), window, cx));
        let mcp_view = cx.new(|cx| McpView::new(store.clone(), window, cx));
        let skills_view = cx.new(|cx| SkillsView::new(store.clone(), window, cx));
        let sessions_view = cx.new(|cx| SessionsView::new(store.clone(), window, cx));
        let enhance_view = cx.new(|cx| EnhanceView::new(store.clone(), window, cx));
        let plugin_market_view = cx.new(|cx| PluginMarketView::new(store.clone(), window, cx));
        let maintenance_view = cx.new(|cx| MaintenanceView::new(store.clone(), window, cx));
        let settings_view = cx.new(|cx| SettingsView::new(store.clone(), window, cx));
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            last_lang: initial_lang,
            plugin_center_view,
            official_accounts_view,
            gemini_accounts_view,
            gemini_enhance_view,
            gemini_mcp_view,
            gemini_skills_view,
            lamplighter_view,
            relay_view,
            mcp_view,
            skills_view,
            sessions_view,
            enhance_view,
            plugin_market_view,
            maintenance_view,
            settings_view,
        }
    }

    fn rebuild_localized_views(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        self.plugin_center_view = cx.new(|cx| PluginCenterView::new(store.clone(), window, cx));
        self.official_accounts_view =
            cx.new(|cx| OfficialAccountsView::new(store.clone(), window, cx));
        self.gemini_accounts_view =
            cx.new(|cx| GeminiAccountsView::new(store.clone(), window, cx));
        self.gemini_enhance_view =
            cx.new(|cx| GeminiEnhanceView::new(store.clone(), window, cx));
        self.gemini_mcp_view = cx.new(|cx| GeminiMcpView::new(store.clone(), window, cx));
        self.gemini_skills_view = cx.new(|cx| GeminiSkillsView::new(store.clone(), window, cx));
        self.lamplighter_view = cx.new(|cx| LamplighterView::new(store.clone(), window, cx));
        self.relay_view = cx.new(|cx| RelayView::new(store.clone(), window, cx));
        self.mcp_view = cx.new(|cx| McpView::new(store.clone(), window, cx));
        self.skills_view = cx.new(|cx| SkillsView::new(store.clone(), window, cx));
        self.sessions_view = cx.new(|cx| SessionsView::new(store.clone(), window, cx));
        self.enhance_view = cx.new(|cx| EnhanceView::new(store.clone(), window, cx));
        self.plugin_market_view = cx.new(|cx| PluginMarketView::new(store.clone(), window, cx));
        self.maintenance_view = cx.new(|cx| MaintenanceView::new(store.clone(), window, cx));
        self.settings_view = cx.new(|cx| SettingsView::new(store, window, cx));
    }

    fn render_application_rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.store.read(cx);
        let active_tool = data.active_tool.clone();
        let codex_running = data.codex_app_running();
        let current_route = data.route;
        let show_tool_selection = !current_route.is_global();
        let theme_mode = data.prefs.theme;
        let lang = data.prefs.language;

        let store_plugin_center = self.store.clone();
        let plugin_center_btn = AppButton::new("rail-plugin-center")
            .ghost()
            .rail_icon()
            .selected(current_route == Route::PluginCenter)
            .icon(Route::PluginCenter.icon())
            .tooltip(Route::PluginCenter.title())
            .on_click(move |_, _, cx| {
                store_plugin_center.update(cx, |s, cx| {
                    if s.route == Route::PluginCenter && !s.active_tool.is_empty() {
                        let back = s.last_workspace_route;
                        s.navigate(back, cx);
                    } else {
                        s.navigate(Route::PluginCenter, cx);
                    }
                });
            })
            .into_any_element();

        let tool_buttons: Vec<AnyElement> = data
            .tool_entries
            .iter()
            .map(|tool| {
                let id = tool.id.clone();
                let selected = show_tool_selection && tool.id == active_tool;
                let running = tool.running || (tool.id == "codex" && codex_running);
                let tip = tool_tooltip(
                    &tool.name,
                    &tool.home_dir,
                    tool.switchable,
                    tool.relay_count,
                    running,
                );
                let store = self.store.clone();
                let switchable = tool.switchable;
                let icon_el = views::plugin_svg_icon(&tool.id, tool.icon_svg.as_deref());

                div()
                    .relative()
                    .child(
                        AppButton::new(SharedString::from(format!("rail-tool-{}", tool.id)))
                            .ghost()
                            .rail_icon()
                            .selected(selected)
                            .disabled(!switchable)
                            .icon(icon_el)
                            .tooltip(tip)
                            .on_click(move |_, _, cx| {
                                let id = id.clone();
                                store.update(cx, |s, cx| s.switch_tool(id, cx));
                            }),
                    )
                    .when(running, |el| {
                        el.child(
                            div()
                                .absolute()
                                .right(px(3.))
                                .bottom(px(3.))
                                .size(px(7.))
                                .rounded_full()
                                .bg(cx.theme().success),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        let has_tools = !tool_buttons.is_empty();

        let global_nav_buttons: Vec<AnyElement> = GLOBAL_NAVIGATION_ROUTES
            .iter()
            .copied()
            .map(|route_id| {
                let selected = current_route == route_id;
                let store = self.store.clone();
                AppButton::new(SharedString::from(format!("rail-global-{route_id:?}")))
                    .ghost()
                    .rail_icon()
                    .selected(selected)
                    .icon(route_id.icon())
                    .tooltip(route_id.title())
                    .on_click(move |_, _, cx| {
                        store.update(cx, |s, cx| {
                            if s.route == route_id {
                                if s.active_tool.is_empty() || s.global_origin_was_plugin_center {
                                    s.navigate(Route::PluginCenter, cx);
                                } else {
                                    let back = s.last_workspace_route;
                                    s.navigate(back, cx);
                                }
                            } else {
                                s.navigate(route_id, cx);
                            }
                        });
                    })
                    .into_any_element()
            })
            .collect();

        let language_label = if lang == Language::En {
            t("切换到中文")
        } else {
            t("切换到英文")
        };
        let theme_label = if theme_mode == UiThemeMode::Dark {
            t("切换到浅色")
        } else {
            t("切换到深色")
        };
        let theme_icon = if theme_mode == UiThemeMode::Dark {
            IconName::Sun
        } else {
            IconName::Moon
        };

        let store_lang = self.store.clone();
        let store_theme = self.store.clone();

        div()
            .v_flex()
            .w(px(56.))
            .h_full()
            .py_3()
            .px_2()
            .items_center()
            .justify_between()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .child(
                div()
                    .v_flex()
                    .items_center()
                    .gap_2()
                    .child(plugin_center_btn)
                    .when(has_tools, |col| {
                        col.child(
                            div()
                                .w(px(28.))
                                .h(px(1.))
                                .my_0p5()
                                .bg(cx.theme().sidebar_border),
                        )
                    })
                    .children(tool_buttons),
            )
            .child(
                div()
                    .v_flex()
                    .items_center()
                    .gap_2()
                    .children(global_nav_buttons)
                    .child(
                        div()
                            .w(px(28.))
                            .h(px(1.))
                            .my_1()
                            .bg(cx.theme().sidebar_border),
                    )
                    .child(
                        AppButton::new("rail-toggle-lang")
                            .ghost()
                            .rail_icon()
                            .icon(IconName::Languages)
                            .tooltip(language_label)
                            .on_click(move |_, _, cx| {
                                store_lang.update(cx, |s, cx| s.toggle_language(cx));
                            }),
                    )
                    .child(
                        AppButton::new("rail-toggle-theme")
                            .ghost()
                            .rail_icon()
                            .icon(theme_icon)
                            .tooltip(theme_label)
                            .on_click(move |_, _, cx| {
                                store_theme.update(cx, |s, cx| s.toggle_theme(cx));
                            }),
                    ),
            )
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.store.read(cx);
        let active_tool = data.active_tool.clone();
        let current_route = data.route;

        let mut top_sections = Vec::new();
        let mut bottom_sections = Vec::new();

        for section in NAVIGATION_SECTIONS {
            let visible: Vec<Route> = section
                .routes
                .iter()
                .copied()
                .filter(|r| r.visible_for_tool(&active_tool))
                .collect();
            if visible.is_empty() {
                continue;
            }

            let items: Vec<AnyElement> = visible
                .into_iter()
                .map(|route_id| {
                    let selected = current_route == route_id;
                    let store = self.store.clone();
                    let bg = if selected {
                        cx.theme().sidebar_accent
                    } else {
                        cx.theme().transparent
                    };
                    let fg = if selected {
                        cx.theme().sidebar_accent_foreground
                    } else {
                        cx.theme().sidebar_foreground
                    };

                    div()
                        .id(SharedString::from(format!("nav-item-{route_id:?}")))
                        .h_flex()
                        .w_full()
                        .h(px(34.))
                        .items_center()
                        .gap_2p5()
                        .px_3()
                        .rounded(px(8.))
                        .cursor_pointer()
                        .bg(bg)
                        .hover(|s| s.bg(cx.theme().sidebar_accent.opacity(0.65)))
                        .on_click(move |_, _, cx| {
                            store.update(cx, |s, cx| s.navigate(route_id, cx));
                        })
                        .child(
                            div()
                                .flex()
                                .size(px(16.))
                                .items_center()
                                .justify_center()
                                .child(
                                    Icon::new(route_id.icon())
                                        .with_size(gpui_kit::component::Size::Size(px(15.)))
                                        .text_color(fg),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_1()
                                .min_w_0()
                                .items_center()
                                .text_size(px(13.))
                                .line_height(px(15.))
                                .truncate()
                                .when(selected, |d| d.font_medium())
                                .text_color(fg)
                                .child(route_id.title_for_tool(&active_tool)),
                        )
                        .into_any_element()
                })
                .collect();

            let block = div()
                .v_flex()
                .w_full()
                .gap_1()
                .child(
                    div()
                        .px_3()
                        .py_1()
                        .text_xs()
                        .font_semibold()
                        .text_color(cx.theme().muted_foreground)
                        .child(t(section.label_zh)),
                )
                .children(items);

            match section.placement {
                SectionPlacement::Top => top_sections.push(block),
                SectionPlacement::Bottom => bottom_sections.push(block),
            }
        }

        div()
            .v_flex()
            .w(px(228.))
            .flex_shrink_0()
            .h_full()
            .p_3()
            .gap_3()
            .justify_between()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().sidebar_border)
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .gap_4()
                    .children(top_sections),
            )
            .child(div().v_flex().flex_shrink_0().w_full().gap_2().children(bottom_sections))
    }

    fn render_topbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.store.read(cx);
        let route = data.route;
        let lang = data.prefs.language;
        let has_active_tool = !data.active_tool.is_empty();
        let show_back_to_plugin_center = route.is_global()
            && route != Route::PluginCenter
            && (data.global_origin_was_plugin_center || !has_active_tool);
        let show_back_to_workspace = route.is_global()
            && has_active_tool
            && (route == Route::PluginCenter || !data.global_origin_was_plugin_center);

        let show_codex_controls = data.active_tool == "codex" && !route.is_global();
        let show_std_controls =
            has_active_tool && data.active_tool != "codex" && !route.is_global();

        let codex_status = data
            .overview
            .as_ref()
            .map(|ov| ov.runtime_health.codex_app.status)
            .unwrap_or("not_checked");
        let codex_running = codex_status == "running";
        let controls_disabled = data.launch_pending || data.overview.is_none();

        let std_detect = data
            .std_plugin_snapshot
            .as_ref()
            .filter(|s| s.plugin_id == data.active_tool)
            .map(|s| s.detect.clone());
        let std_pending = data.std_plugin_launch_pending;

        let store_stop = self.store.clone();
        let store_launch = self.store.clone();
        let store_back_pc = self.store.clone();
        let store_back_ws = self.store.clone();

        let std_controls_el: Option<AnyElement> = if show_std_controls {
            std_detect
                .filter(|d| !d.targets.is_empty())
                .map(|detect| {
                    let mut elems: Vec<AnyElement> = Vec::new();
                    if detect.launch_conflict
                        && let Some(first_tgt) = detect.targets.first()
                    {
                        let tkey = first_tgt.key.clone();
                        let tlbl = if lang == Language::En && !first_tgt.label_en.is_empty() {
                            first_tgt.label_en.clone()
                        } else {
                            first_tgt.label_zh.clone()
                        };
                        let st_clean = self.store.clone();
                        elems.push(
                            AppButton::new("topbar-clean-restart-std")
                                .danger()
                                .small()
                                .disabled(std_pending)
                                .icon(IconName::RotateCcw)
                                .label(t("清理冲突"))
                                .on_click(move |_, _, cx| {
                                    let tk = tkey.clone();
                                    let tl = tlbl.clone();
                                    st_clean.update(cx, |s, cx| {
                                        s.request_action_confirm(
                                            PendingActionConfirm::RestartStandardPluginTarget {
                                                target: tk,
                                                label: tl,
                                                clean_conflict: true,
                                            },
                                            cx,
                                        );
                                    });
                                })
                                .into_any_element(),
                        );
                    }

                    let single_target = detect.targets.len() == 1;
                    for (idx, tgt) in detect.targets.iter().enumerate() {
                        let tlbl = if lang == Language::En && !tgt.label_en.is_empty() {
                            tgt.label_en.clone()
                        } else {
                            tgt.label_zh.clone()
                        };
                        let dot_color = if tgt.running {
                            cx.theme().success
                        } else {
                            cx.theme().warning
                        };

                        let mut capsule = div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .pl_3()
                            .pr_1p5()
                            .py_1()
                            .rounded(px(9.))
                            .bg(cx.theme().secondary.opacity(0.28))
                            .border_1()
                            .border_color(cx.theme().border)
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .size(px(7.))
                                            .rounded_full()
                                            .bg(dot_color),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_medium()
                                            .text_color(cx.theme().foreground)
                                            .child(tlbl.clone()),
                                    ),
                            );

                        if single_target
                            && let Some(ref extra) = tgt.extra_badge
                            && !extra.is_empty()
                        {
                            capsule = capsule.child(AppBadge::info(t(extra)));
                        }

                        capsule = capsule.child(
                            div()
                                .w(px(1.))
                                .h(px(14.))
                                .bg(cx.theme().border),
                        );

                        if tgt.running {
                            let st_stop = self.store.clone();
                            let tkey = tgt.key.clone();
                            let tlbl_stop = tlbl.clone();
                            capsule = capsule.child(
                                AppButton::new(SharedString::from(format!(
                                    "topbar-stop-std-{}",
                                    tgt.key
                                )))
                                .ghost()
                                .small_icon()
                                .disabled(std_pending)
                                .icon(IconName::PowerOff)
                                .tooltip(tf("停止 {0}", &[&tlbl]))
                                .on_click(move |_, _, cx| {
                                    let tk = tkey.clone();
                                    let tl = tlbl_stop.clone();
                                    st_stop.update(cx, |s, cx| {
                                        s.request_action_confirm(
                                            PendingActionConfirm::StopStandardPluginTarget {
                                                target: tk,
                                                label: tl,
                                            },
                                            cx,
                                        );
                                    });
                                }),
                            );
                        }

                        let st_launch = self.store.clone();
                        let tkey = tgt.key.clone();
                        let tlbl_launch = tlbl.clone();
                        let is_running = tgt.running;
                        let launch_btn = AppButton::new(SharedString::from(format!(
                            "topbar-launch-std-{}",
                            tgt.key
                        )))
                        .small()
                        .disabled(std_pending)
                        .icon(if is_running {
                            IconName::RotateCcw
                        } else {
                            IconName::Rocket
                        })
                        .label(if is_running {
                            t("重启")
                        } else {
                            t("启动")
                        });
                        let launch_btn = if is_running {
                            launch_btn.outline()
                        } else if idx == 0 {
                            launch_btn.primary()
                        } else {
                            launch_btn.secondary()
                        };
                        capsule = capsule.child(launch_btn.on_click(move |_, _, cx| {
                            let tk = tkey.clone();
                            let tl = tlbl_launch.clone();
                            st_launch.update(cx, |s, cx| {
                                if is_running {
                                    s.request_action_confirm(
                                        PendingActionConfirm::RestartStandardPluginTarget {
                                            target: tk,
                                            label: tl,
                                            clean_conflict: false,
                                        },
                                        cx,
                                    );
                                } else {
                                    s.launch_standard_plugin_target_now(tk, false, false, cx);
                                }
                            });
                        }));

                        elems.push(capsule.into_any_element());
                    }

                    div()
                        .h_flex()
                        .flex_wrap()
                        .justify_end()
                        .items_center()
                        .gap_2()
                        .children(elems)
                        .into_any_element()
                })
        } else {
            None
        };

        div()
            .h_flex()
            .flex_wrap()
            .w_full()
            .px_6()
            .py_4()
            .items_center()
            .justify_between()
            .gap_3()
            .bg(cx.theme().background)
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .v_flex()
                    .flex_1()
                    .min_w(px(220.))
                    .gap_1()
                    .child(
                        div()
                            .text_lg()
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(route.title_for_tool(&data.active_tool)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(route.subtitle()),
                    ),
            )
            .when(show_back_to_plugin_center, |bar| {
                bar.child(
                    AppButton::new("topbar-back-plugin-center")
                        .outline()
                        .small()
                        .icon(IconName::ArrowLeft)
                        .label(t("返回插件中心"))
                        .on_click(move |_, _, cx| {
                            store_back_pc.update(cx, |s, cx| {
                                s.navigate(Route::PluginCenter, cx);
                            });
                        }),
                )
            })
            .when(show_back_to_workspace, |bar| {
                bar.child(
                    AppButton::new("topbar-back-workspace")
                        .outline()
                        .small()
                        .icon(IconName::ArrowLeft)
                        .label(t("返回工作区"))
                        .on_click(move |_, _, cx| {
                            store_back_ws.update(cx, |s, cx| {
                                let target = if s.last_workspace_route.visible_for_tool(&s.active_tool)
                                    && !s.last_workspace_route.is_global()
                                {
                                    s.last_workspace_route
                                } else {
                                    Route::Overview
                                };
                                s.navigate(target, cx);
                            });
                        }),
                )
            })
            .when(show_codex_controls, |bar| {
                let dot_color = match status_tone(codex_status) {
                    StatusTone::Good => cx.theme().success,
                    StatusTone::Bad => cx.theme().danger,
                    StatusTone::Warn => cx.theme().warning,
                };
                let status_tip = format!("Codex {}", status_label(codex_status));

                bar.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .pl_3()
                        .pr_1p5()
                        .py_1()
                        .rounded(px(9.))
                        .bg(cx.theme().secondary.opacity(0.28))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1p5()
                                .child(div().size(px(7.)).rounded_full().bg(dot_color))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_medium()
                                        .text_color(cx.theme().foreground)
                                        .child(status_tip),
                                ),
                        )
                        .child(div().w(px(1.)).h(px(14.)).bg(cx.theme().border))
                        .when(codex_running, |row| {
                            row.child(
                                AppButton::new("topbar-stop-codex")
                                    .ghost()
                                    .small_icon()
                                    .disabled(controls_disabled)
                                    .icon(IconName::PowerOff)
                                    .tooltip(t("停止 Codex"))
                                    .on_click(move |_, _, cx| {
                                        store_stop.update(cx, |s, cx| {
                                            s.request_action_confirm(
                                                PendingActionConfirm::StopCodex,
                                                cx,
                                            )
                                        });
                                    }),
                            )
                        })
                        .child({
                            let btn = AppButton::new("topbar-launch-or-restart-codex")
                                .small()
                                .disabled(controls_disabled)
                                .icon(if codex_running {
                                    IconName::RotateCcw
                                } else {
                                    IconName::Rocket
                                })
                                .label(if codex_running {
                                    t("重启")
                                } else {
                                    t("启动")
                                });
                            let btn = if codex_running {
                                btn.outline()
                            } else {
                                btn.primary()
                            };
                            btn.on_click(move |_, _, cx| {
                                store_launch.update(cx, |s, cx| {
                                    if codex_running {
                                        s.request_action_confirm(
                                            PendingActionConfirm::RestartCodex,
                                            cx,
                                        );
                                    } else {
                                        s.launch_codex(cx);
                                    }
                                });
                            })
                        }),
                )
            })
            .when_some(std_controls_el, |bar, el| bar.child(el))
    }

    fn render_floating_toast(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let notice = self.store.read(cx).notice.clone()?;
        let store_dismiss = self.store.clone();
        let is_dark = cx.theme().is_dark();
        let (border_color, bg_color, icon_color, icon_name) = match notice.tone {
            StatusTone::Good => (
                cx.theme().success.opacity(0.65),
                if is_dark {
                    hsla(146.0 / 360.0, 0.34, 0.13, 0.97)
                } else {
                    hsla(146.0 / 360.0, 0.45, 0.95, 0.98)
                },
                cx.theme().success,
                IconName::CircleCheck,
            ),
            StatusTone::Bad => (
                cx.theme().danger.opacity(0.65),
                if is_dark {
                    hsla(0.0, 0.38, 0.14, 0.97)
                } else {
                    hsla(0.0, 0.55, 0.96, 0.98)
                },
                cx.theme().danger,
                IconName::CircleX,
            ),
            StatusTone::Warn => (
                cx.theme().warning.opacity(0.65),
                if is_dark {
                    hsla(38.0 / 360.0, 0.40, 0.14, 0.97)
                } else {
                    hsla(38.0 / 360.0, 0.65, 0.95, 0.98)
                },
                cx.theme().warning,
                IconName::Info,
            ),
        };

        let wrapped_message = views::soft_wrap_long_text(&notice.message, 220);
        let has_message = !wrapped_message.is_empty();

        Some(
            deferred(
                div()
                    .absolute()
                    .top(px(14.))
                    .left_0()
                    .right_0()
                    .h_flex()
                    .justify_center()
                    .px_6()
                    .child(
                        div()
                            .id("floating-toast-card")
                            .occlude()
                            .h_flex()
                            .w(px(580.))
                            .max_w_full()
                            .overflow_hidden()
                            .items_start()
                            .justify_between()
                            .gap_3()
                            .px_4()
                            .py_2p5()
                            .rounded(px(10.))
                            .bg(bg_color)
                            .border_1()
                            .border_color(border_color)
                            .shadow_lg()
                            .child(
                                div()
                                    .h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .items_start()
                                    .gap_2p5()
                                    .child(
                                        div()
                                            .pt_0p5()
                                            .flex_shrink_0()
                                            .child(Icon::new(icon_name).small().text_color(icon_color)),
                                    )
                                    .child(
                                        div()
                                            .v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .w_full()
                                                    .min_w_0()
                                                    .truncate()
                                                    .text_xs()
                                                    .font_semibold()
                                                    .text_color(cx.theme().foreground)
                                                    .child(notice.title),
                                            )
                                            .when(has_message, |d| {
                                                d.child(
                                                    div()
                                                        .w_full()
                                                        .min_w_0()
                                                        .max_h(px(90.))
                                                        .overflow_hidden()
                                                        .text_xs()
                                                        .line_height(px(18.))
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child(wrapped_message),
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                div().flex_shrink_0().child(
                                    AppButton::new("dismiss-floating-notice")
                                        .ghost()
                                        .small_icon()
                                        .icon(IconName::X)
                                        .on_click(move |_, _, cx| {
                                            store_dismiss.update(cx, |s, cx| s.clear_notice(cx));
                                        }),
                                ),
                            ),
                    ),
            )
            .with_priority(10)
            .into_any_element(),
        )
    }

    fn render_confirm_modal_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let data = self.store.read(cx);

        // 1. Codex 官方账号切换 / 重新应用确认弹窗
        if let Some(target) = data.use_confirm_account.clone() {
            let email = target.email.clone();
            let is_reapply = target.is_active;
            let id_only = target.id.clone();
            let id_restart = target.id.clone();
            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_only = self.store.clone();
            let st_restart = self.store.clone();

            let title = if is_reapply {
                t("重新应用官方账号")
            } else {
                t("切换官方账号")
            };
            let body = tf("请选择官方账号「{0}」的生效方式：", &[&email]);

            return Some(views::modal_dialog_overlay(
                cx,
                "modal-use-official-account",
                title,
                body,
                false,
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| s.dismiss_all_confirm_modals(cx));
                },
                vec![
                    AppButton::new("confirm-use-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.use_confirm_account = None;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    AppButton::new("confirm-use-only")
                        .secondary()
                        .small()
                        .icon(IconName::CircleCheck)
                        .label(t("仅切换（重启生效）"))
                        .on_click(move |_, _, cx| {
                            let id = id_only.clone();
                            st_only.update(cx, |s, cx| s.switch_official_account(id, false, cx));
                        })
                        .into_any_element(),
                    AppButton::new("confirm-use-and-restart")
                        .primary()
                        .small()
                        .icon(IconName::Rocket)
                        .label(t("切换并重启 Codex"))
                        .on_click(move |_, _, cx| {
                            let id = id_restart.clone();
                            st_restart.update(cx, |s, cx| s.switch_official_account(id, true, cx));
                        })
                        .into_any_element(),
                ],
            ));
        }

        // 2. Codex 官方账号删除确认弹窗
        if let Some(target) = data.delete_confirm_account.clone() {
            let email = target.email.clone();
            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_exec = self.store.clone();

            return Some(views::modal_dialog_overlay(
                cx,
                "modal-delete-official-account",
                t("删除官方账号"),
                tf("确定删除官方账号「{0}」吗？删除后将从本地账号列表中移除。", &[&email]),
                true,
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| s.dismiss_all_confirm_modals(cx));
                },
                vec![
                    AppButton::new("confirm-del-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.delete_confirm_account = None;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    AppButton::new("confirm-del-execute")
                        .danger()
                        .small()
                        .icon(IconName::Trash)
                        .label(t("确认删除"))
                        .on_click(move |_, _, cx| {
                            let acc = target.clone();
                            st_exec.update(cx, |s, cx| s.delete_official_account(acc, cx));
                        })
                        .into_any_element(),
                ],
            ));
        }

        // 3. Codex 供应商配置切换 / 重新应用确认弹窗
        if let Some(target_id) = data.use_confirm_relay_id.clone() {
            let official_account_active = data
                .official_snapshot
                .as_ref()
                .is_some_and(|s| s.accounts.iter().any(|a| a.is_active));
            let is_reapply = !official_account_active && data.settings.active_relay_id == target_id;
            let display_name = data
                .settings
                .relay_profiles
                .iter()
                .find(|p| p.id == target_id)
                .map(|p| {
                    if p.name.trim().is_empty() {
                        p.id.clone()
                    } else {
                        p.name.clone()
                    }
                })
                .unwrap_or_else(|| target_id.clone());
            let id_only = target_id.clone();
            let id_restart = target_id;
            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_only = self.store.clone();
            let st_restart = self.store.clone();

            let title = if is_reapply {
                t("重新应用供应商配置")
            } else {
                t("切换供应商配置")
            };
            let body = tf("请选择供应商「{0}」的生效方式：", &[&display_name]);

            return Some(views::modal_dialog_overlay(
                cx,
                "modal-use-relay-profile",
                title,
                body,
                false,
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| s.dismiss_all_confirm_modals(cx));
                },
                vec![
                    AppButton::new("relay-use-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.use_confirm_relay_id = None;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    AppButton::new("relay-use-only")
                        .secondary()
                        .small()
                        .icon(IconName::CircleCheck)
                        .label(t("仅切换（重启生效）"))
                        .on_click(move |_, _, cx| {
                            let id = id_only.clone();
                            st_only.update(cx, |s, cx| s.switch_relay_profile(id, false, cx));
                        })
                        .into_any_element(),
                    AppButton::new("relay-use-restart")
                        .primary()
                        .small()
                        .icon(IconName::Rocket)
                        .label(t("切换并重启 Codex"))
                        .on_click(move |_, _, cx| {
                            let id = id_restart.clone();
                            st_restart.update(cx, |s, cx| s.switch_relay_profile(id, true, cx));
                        })
                        .into_any_element(),
                ],
            ));
        }

        // 4. Codex 供应商删除确认弹窗
        if let Some(del_id) = data.delete_confirm_relay_id.clone() {
            let display_name = data
                .settings
                .relay_profiles
                .iter()
                .find(|p| p.id == del_id)
                .map(|p| {
                    if p.name.trim().is_empty() {
                        p.id.clone()
                    } else {
                        p.name.clone()
                    }
                })
                .unwrap_or_else(|| del_id.clone());
            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_del = self.store.clone();

            return Some(views::modal_dialog_overlay(
                cx,
                "modal-delete-relay-profile",
                t("删除供应商"),
                tf("确定删除供应商「{0}」吗？", &[&display_name]),
                true,
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| s.dismiss_all_confirm_modals(cx));
                },
                vec![
                    AppButton::new("relay-del-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.delete_confirm_relay_id = None;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    AppButton::new("relay-del-confirm")
                        .danger()
                        .small()
                        .icon(IconName::Trash)
                        .label(t("确认删除"))
                        .on_click(move |_, _, cx| {
                            let id = del_id.clone();
                            st_del.update(cx, |s, cx| s.delete_relay(id, cx));
                        })
                        .into_any_element(),
                ],
            ));
        }

        // 7. 设置页恢复默认设置确认弹窗
        if data.reset_confirm_open {
            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_exec = self.store.clone();

            return Some(views::modal_dialog_overlay(
                cx,
                "modal-reset-settings",
                t("确认恢复默认设置？"),
                t("此操作会将增强开关与常规偏好重置为出厂默认值（已保存的账号凭据与代理列表不受影响）。"),
                true,
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| s.dismiss_all_confirm_modals(cx));
                },
                vec![
                    AppButton::new("set-reset-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.reset_confirm_open = false;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    AppButton::new("set-reset-exec")
                        .danger()
                        .small()
                        .icon(IconName::Trash)
                        .label(t("确认重置"))
                        .on_click(move |_, _, cx| {
                            st_exec.update(cx, |s, cx| s.reset_all_settings_now(cx));
                        })
                        .into_any_element(),
                ],
            ));
        }

        // 8. 本地会话删除确认弹窗
        if let Some(sess) = data.session_delete_confirm.clone() {
            let title_disp = if sess.title.trim().is_empty() {
                sess.id.clone()
            } else {
                sess.title.clone()
            };
            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_exec = self.store.clone();

            return Some(views::modal_dialog_overlay(
                cx,
                "modal-delete-session",
                format!("{}：「{title_disp}」", t("确认删除本地会话")),
                t("删除前将自动归档至本地备份存储，并同步移除 SQLite 与 session_index 记录。"),
                true,
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| s.dismiss_all_confirm_modals(cx));
                },
                vec![
                    AppButton::new("sess-del-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.session_delete_confirm = None;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    AppButton::new("sess-del-ok")
                        .danger()
                        .small()
                        .icon(IconName::Trash)
                        .label(t("确认删除"))
                        .on_click(move |_, _, cx| {
                            let target = sess.clone();
                            st_exec.update(cx, |s, cx| s.confirm_delete_session(target, cx));
                        })
                        .into_any_element(),
                ],
            ));
        }

        // 9. Agent 缓存清理确认弹窗
        if data.cache_confirm_open {
            let (selected_files, selected_bytes) = data
                .cache_report
                .as_ref()
                .map(|r| {
                    r.groups
                        .iter()
                        .filter(|g| data.cache_selected_ids.contains(&g.id))
                        .fold((0usize, 0u64), |(fc, bc), g| {
                            (fc + g.eligible_files, bc + g.eligible_bytes)
                        })
                })
                .unwrap_or((0, 0));
            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_exec = self.store.clone();

            return Some(views::modal_dialog_overlay(
                cx,
                "modal-clean-cache",
                t("确认执行缓存清理"),
                tf(
                    "即将清理 {0} 个过期缓存文件，预计释放 {1}（自动保留最近 24 小时内的活跃文件，绝不触碰会话与凭据）。",
                    &[
                        &selected_files.to_string(),
                        &format_bytes_human(selected_bytes),
                    ],
                ),
                true,
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| s.dismiss_all_confirm_modals(cx));
                },
                vec![
                    AppButton::new("cache-confirm-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.cache_confirm_open = false;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    AppButton::new("cache-confirm-exec")
                        .danger()
                        .small()
                        .icon(IconName::Trash)
                        .label(t("确认清理"))
                        .on_click(move |_, _, cx| {
                            st_exec.update(cx, |s, cx| s.clean_selected_agent_cache(cx));
                        })
                        .into_any_element(),
                ],
            ));
        }

        // 9.5 服务商插件卸载确认弹窗（支持可选清理 ~/.swivox 本地插件数据）
        if let Some((_, plugin_name)) = data.plugin_uninstall_confirm.clone() {
            let purge_checked = data.plugin_uninstall_purge_data;
            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_exec = self.store.clone();
            let st_chk = self.store.clone();
            let st_row = self.store.clone();

            let content = div()
                .v_flex()
                .w_full()
                .gap_3p5()
                .child(
                    div()
                        .text_sm()
                        .line_height(px(20.))
                        .text_color(cx.theme().muted_foreground)
                        .child(tf(
                            "确定卸载服务商插件「{0}」吗？卸载后该插件将从左侧栏移除，后台轮询与点灯人自动点火也会立即停止。",
                            &[&plugin_name],
                        )),
                )
                .child(
                    div()
                        .h_flex()
                        .w_full()
                        .items_center()
                        .gap_3()
                        .p_3()
                        .rounded(px(8.))
                        .bg(cx.theme().secondary.opacity(if purge_checked { 0.35 } else { 0.18 }))
                        .border_1()
                        .border_color(if purge_checked {
                            cx.theme().danger.opacity(0.5)
                        } else {
                            cx.theme().border
                        })
                        .child(
                            Checkbox::new("plugin-uninstall-purge-chk")
                                .checked(purge_checked)
                                .on_change(move |_, _, cx| {
                                    st_chk.update(cx, |s, cx| {
                                        s.plugin_uninstall_purge_data =
                                            !s.plugin_uninstall_purge_data;
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            div()
                                .id("plugin-uninstall-purge-row")
                                .flex_1()
                                .min_w_0()
                                .cursor_pointer()
                                .text_xs()
                                .line_height(px(18.))
                                .text_color(cx.theme().foreground)
                                .on_click(move |_, _, cx| {
                                    st_row.update(cx, |s, cx| {
                                        s.plugin_uninstall_purge_data =
                                            !s.plugin_uninstall_purge_data;
                                        cx.notify();
                                    });
                                })
                                .child(t(
                                    "同时彻底清理该插件在 ~/.swivox 下的本地账号与状态数据（不会触碰官方客户端自身目录）",
                                )),
                        ),
                )
                .into_any_element();

            return Some(views::modal_content_overlay(
                cx,
                "modal-uninstall-provider-plugin",
                t("确认卸载服务商插件？"),
                None,
                px(540.),
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| s.dismiss_all_confirm_modals(cx));
                },
                content,
                vec![
                    AppButton::new("plugin-uninstall-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.plugin_uninstall_confirm = None;
                                s.plugin_uninstall_purge_data = false;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    AppButton::new("plugin-uninstall-confirm")
                        .danger()
                        .small()
                        .icon(IconName::Trash)
                        .label(t("确认卸载"))
                        .on_click(move |_, _, cx| {
                            st_exec.update(cx, |s, cx| s.confirm_uninstall_provider_plugin(cx));
                        })
                        .into_any_element(),
                ],
            ));
        }

        // 10. 通用高影响操作二次确认弹窗（进程停止/重启/接管、配置删除/卸载/清空、指纹与索引重写、手动点火）
        if let Some(action) = data.pending_action_confirm.clone() {
            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_exec = self.store.clone();
            let action_exec = action.clone();

            let (title, body, is_danger, confirm_label, confirm_icon) = match &action {
                PendingActionConfirm::StopCodex => (
                    t("确认停止 Codex？"),
                    t("停止后将关闭当前运行中的 Codex 桌面实例与本地协议代理，正在生成的回复将被中断。"),
                    true,
                    t("确认停止"),
                    IconName::PowerOff,
                ),
                PendingActionConfirm::RestartCodex => (
                    t("确认重启 Codex？"),
                    t("将关闭并重新拉起当前运行中的 Codex 桌面实例，正在进行中的任务将被中断。"),
                    false,
                    t("确认重启"),
                    IconName::Rocket,
                ),
                PendingActionConfirm::StopStandardPluginTarget { label, .. } => (
                    tf("确认停止 {0}？", &[label]),
                    tf(
                        "将关闭当前正在运行的「{0}」客户端及相关后台辅助进程，请确保未保存的内容已妥善保存。",
                        &[label],
                    ),
                    true,
                    t("确认停止"),
                    IconName::PowerOff,
                ),
                PendingActionConfirm::RestartStandardPluginTarget {
                    label,
                    clean_conflict,
                    ..
                } => {
                    if *clean_conflict {
                        (
                            tf("确认清理冲突并重启 {0}？", &[label]),
                            tf(
                                "将强制结束残留冲突的「{0}」进程，并按当前免 TUN 隔离代理配置重新启动。",
                                &[label],
                            ),
                            true,
                            t("清理并重启"),
                            IconName::RotateCcw,
                        )
                    } else {
                        (
                            tf("确认重启 {0}？", &[label]),
                            tf(
                                "将关闭并按当前免 TUN 隔离代理配置重新拉起「{0}」。",
                                &[label],
                            ),
                            false,
                            t("确认重启"),
                            IconName::Rocket,
                        )
                    }
                }
                PendingActionConfirm::StopMultiInstance { label, .. } => (
                    t("确认结束多开实例？"),
                    tf("确定结束独立运行的 Codex 多开实例「{0}」吗？", &[label]),
                    true,
                    t("确认结束"),
                    IconName::PowerOff,
                ),
                PendingActionConfirm::RestartMultiInstance { label, .. } => (
                    t("确认重启多开实例？"),
                    tf("确定关闭并重启独立运行的 Codex 多开实例「{0}」吗？", &[label]),
                    false,
                    t("确认重启"),
                    IconName::RotateCcw,
                ),
                PendingActionConfirm::TriggerTakeoverNow => (
                    t("确认立即接管运行实例？"),
                    t("将平滑重启当前正在运行的官方 Codex 实例，并自动挂载 Swivox 渲染层增强与本地协议代理。"),
                    false,
                    t("确认接管"),
                    IconName::Rocket,
                ),
                PendingActionConfirm::DeleteMcpEntry { id } => (
                    t("删除 MCP 服务器"),
                    tf(
                        "确定从受管列表移除 MCP 服务器「{0}」并同步更新 config.toml 吗？",
                        &[id],
                    ),
                    true,
                    t("确认删除"),
                    IconName::Trash,
                ),
                PendingActionConfirm::SyncMcpToLive {
                    managed_count,
                    live_count,
                } => (
                    t("确认同步 MCP 至 config.toml？"),
                    tf(
                        "即将把当前托管的 {0} 个 MCP 服务器写入本机 ~/.codex/config.toml（当前文件内有 {1} 个生效项）。",
                        &[&managed_count.to_string(), &live_count.to_string()],
                    ),
                    false,
                    t("确认同步"),
                    IconName::RefreshCw,
                ),
                PendingActionConfirm::UninstallSkill { name, .. } => (
                    t("确认卸载 Skill？"),
                    tf(
                        "确定从本地 Codex 技能目录卸载「{0}」吗？卸载前将自动归档至下方本地备份区。",
                        &[name],
                    ),
                    true,
                    t("确认卸载"),
                    IconName::Trash,
                ),
                PendingActionConfirm::DeleteSkillRepo { key } => (
                    t("删除 Skill 仓库源"),
                    tf("确定从技能源列表移除仓库「{0}」吗？", &[key]),
                    true,
                    t("确认删除"),
                    IconName::Trash,
                ),
                PendingActionConfirm::RestoreSkillBackup { label, .. } => (
                    t("确认从备份恢复 Skill？"),
                    tf(
                        "将使用备份「{0}」还原本地 Skill 目录；若当前存在同名 Skill 将被覆盖。",
                        &[label],
                    ),
                    false,
                    t("确认恢复"),
                    IconName::RotateCcw,
                ),
                PendingActionConfirm::DeleteSkillBackup { label, .. } => (
                    t("彻底删除 Skill 备份"),
                    tf(
                        "确定永久删除本地备份「{0}」吗？删除后将无法再恢复该历史归档。",
                        &[label],
                    ),
                    true,
                    t("彻底删除"),
                    IconName::Trash,
                ),
                PendingActionConfirm::DeleteUserScript { name, .. } => (
                    t("卸载本地用户脚本"),
                    tf(
                        "确定从 ~/.swivox/user_scripts 删除拓展脚本「{0}」吗？",
                        &[name],
                    ),
                    true,
                    t("确认卸载"),
                    IconName::Trash,
                ),
                PendingActionConfirm::RemoveProxyNode { name, url, .. } => (
                    t("删除代理节点"),
                    tf(
                        "确定从代理节点列表中移除「{0}（{1}）」吗？正在使用该节点的客户端或账号将自动回退为跟随系统代理。",
                        &[name, url],
                    ),
                    true,
                    t("确认删除"),
                    IconName::Trash,
                ),
                PendingActionConfirm::ClearAppLogs => (
                    t("确认清空运行日志？"),
                    t("确定清空 ~/.swivox/swivox.log 中的全部历史运行与诊断日志记录吗？此操作不可撤销。"),
                    true,
                    t("确认清空"),
                    IconName::Trash,
                ),
                PendingActionConfirm::RemoveAllEnvConflicts { summary } => (
                    t("备份并移除冲突环境变量"),
                    tf(
                        "将自动备份并清理以下可能覆盖供应商配置的环境变量：{0}。",
                        &[summary],
                    ),
                    true,
                    t("备份并移除"),
                    IconName::Trash,
                ),
                PendingActionConfirm::CustomPluginAction {
                    title,
                    body,
                    confirm_label,
                    ..
                } => (
                    title.clone(),
                    body.clone(),
                    false,
                    confirm_label.clone(),
                    IconName::Wrench,
                ),
                PendingActionConfirm::ResetImageOverlay => (
                    t("恢复默认背景图层"),
                    t("确定清空已配置的自定义背景壁纸路径，并将图层不透明度与填充模式恢复为默认值吗？"),
                    true,
                    t("确认恢复"),
                    IconName::RotateCcw,
                ),
                PendingActionConfirm::RepairSessionIndex => (
                    t("确认修复本地会话索引？"),
                    t("将扫描本地 SQLite 会话数据库与 rollout 文件并对齐重建 session_index（执行前会自动备份原索引文件）。"),
                    false,
                    t("开始修复"),
                    IconName::Wrench,
                ),
                PendingActionConfirm::ApplyStaleSessionCleanup { count } => (
                    t("清理孤立会话索引记录"),
                    tf(
                        "即将备份原索引并清理 {0} 条仅存在于索引中的孤立失效记录（不会删除任何真实对话文件）。",
                        &[&count.to_string()],
                    ),
                    true,
                    t("备份并清理"),
                    IconName::Trash,
                ),
                PendingActionConfirm::SyncHistoryProviders => (
                    t("一键对齐历史会话供应商归属"),
                    t("将扫描并批量对齐本地 SQLite 数据库与 rollout 文件中的供应商归属标识，使历史会话重新显示在列表中（自动创建完整备份）。"),
                    false,
                    t("确认对齐"),
                    IconName::RefreshCw,
                ),
                PendingActionConfirm::ManualIgniteLamplighter {
                    display_label,
                    effective_proxy,
                    ..
                } => (
                    t("确认立即手动点火？"),
                    tf(
                        "将通过隔离代理「{1}」向「{0}」发送极小点火请求；若当前尚未开启 5 小时周期，将立即触发新一轮 5 小时额度倒计时。",
                        &[display_label, effective_proxy],
                    ),
                    false,
                    t("立即点火"),
                    IconName::Zap,
                ),
                PendingActionConfirm::ReauthOfficialAccount { account } => (
                    t("确认重新授权官方账号？"),
                    tf(
                        "将打开浏览器为官方账号「{0}」发起 OAuth 重新授权并更新本地令牌与配额（原备注、绑定供应商与专属代理保持不变）。",
                        &[&account.email],
                    ),
                    false,
                    t("确认重新授权"),
                    IconName::KeyRound,
                ),
                PendingActionConfirm::ReauthStandardPluginAccount { email, .. } => (
                    t("确认重新授权账号？"),
                    tf(
                        "将打开浏览器为账号「{0}」发起 OAuth 重新授权并更新本地令牌与配额（原备注与专属代理保持不变）。",
                        &[email],
                    ),
                    false,
                    t("确认重新授权"),
                    IconName::KeyRound,
                ),
                PendingActionConfirm::DeleteStandardMcpEntry { id } => (
                    t("删除 MCP 服务器"),
                    tf("确定移除 MCP 服务器「{0}」吗？", &[id]),
                    true,
                    t("确认删除"),
                    IconName::Trash,
                ),
                PendingActionConfirm::UninstallStandardSkill { name, .. } => (
                    t("确认卸载 Skill？"),
                    tf(
                        "确定卸载本地技能「{0}」吗？卸载前将自动归档至本地备份区。",
                        &[name],
                    ),
                    true,
                    t("确认卸载"),
                    IconName::Trash,
                ),
                PendingActionConfirm::DeleteStandardSkillRepo { key } => (
                    t("删除 Skill 仓库源"),
                    tf("确定从技能源列表移除仓库「{0}」吗？", &[key]),
                    true,
                    t("确认删除"),
                    IconName::Trash,
                ),
                PendingActionConfirm::RestoreStandardSkillBackup { label, .. } => (
                    t("确认从备份恢复 Skill？"),
                    tf(
                        "将使用备份「{0}」还原本地同名技能目录；若当前存在同名技能将被覆盖。",
                        &[label],
                    ),
                    false,
                    t("确认恢复"),
                    IconName::RotateCcw,
                ),
                PendingActionConfirm::DeleteStandardSkillBackup { label, .. } => (
                    t("彻底删除 Skill 备份"),
                    tf(
                        "确定永久删除技能备份「{0}」吗？删除后将无法再恢复该历史归档。",
                        &[label],
                    ),
                    true,
                    t("彻底删除"),
                    IconName::Trash,
                ),
                PendingActionConfirm::RollbackProviderPlugin {
                    name,
                    target_version,
                    ..
                } => (
                    t("确认回退插件版本？"),
                    tf(
                        "将把「{0}」回退至上一本地备份版本 v{1}（账号与配置数据保持不变）。",
                        &[name, target_version],
                    ),
                    false,
                    tf("回退至 v{0}", &[target_version]),
                    IconName::RotateCcw,
                ),
            };

            let exec_btn = AppButton::new("pending-action-confirm-exec")
                .small()
                .icon(confirm_icon)
                .label(confirm_label);
            let exec_btn = if is_danger {
                exec_btn.danger()
            } else {
                exec_btn.primary()
            };

            return Some(views::modal_dialog_overlay(
                cx,
                "modal-pending-action-confirm",
                title,
                body,
                is_danger,
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| s.dismiss_all_confirm_modals(cx));
                },
                vec![
                    AppButton::new("pending-action-confirm-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.pending_action_confirm = None;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    exec_btn
                        .on_click(move |_, _, cx| {
                            let act = action_exec.clone();
                            st_exec.update(cx, |s, cx| s.execute_confirmed_action(act, cx));
                        })
                        .into_any_element(),
                ],
            ));
        }

        // 11. Codex 官方账号编辑弹窗（备注与专属代理）
        if let Some(edit_id) = data.editing_account_id.clone()
            && let Some(acc) = data
                .official_snapshot
                .as_ref()
                .and_then(|s| s.accounts.iter().find(|a| a.id == edit_id))
                .cloned()
        {
            let (edit_label_input, edit_proxy_input) =
                self.official_accounts_view.read(cx).edit_inputs();
            let cur_pmode = data.official_edit_proxy_mode.clone();
            let proxy_nodes = data.network_proxy_snapshot.config.nodes.clone();
            let plan_raw = acc
                .plan_type
                .as_deref()
                .or_else(|| acc.quota.as_ref().and_then(|q| q.plan_type.as_deref()));
            let plan_label = format_plan_display_name(plan_raw);
            let subtitle = if plan_label.is_empty() {
                acc.email.clone()
            } else {
                format!("{} · {}", acc.email, plan_label)
            };

            let mut proxy_choices: Vec<(String, String)> = vec![
                ("inherit".to_string(), t("跟随 Codex 客户端代理")),
                ("direct".to_string(), t("强制直连")),
            ];
            for n in &proxy_nodes {
                proxy_choices.push((format!("node:{}", n.id), n.name.clone()));
            }
            proxy_choices.push(("custom".to_string(), t("自定义地址")));

            let pmode_btns: Vec<AnyElement> = proxy_choices
                .into_iter()
                .map(|(m, lbl)| {
                    let selected = cur_pmode == m;
                    let st_pmode = self.store.clone();
                    let btn = AppButton::new(SharedString::from(format!(
                        "official-modal-pmode-{m}"
                    )))
                    .small()
                    .label(lbl);
                    let btn = if selected {
                        btn.selected(true)
                    } else {
                        btn.outline()
                    };
                    btn.on_click(move |_, _, cx| {
                        let next = m.clone();
                        st_pmode.update(cx, |s, cx| {
                            s.official_edit_proxy_mode = next;
                            cx.notify();
                        });
                    })
                    .into_any_element()
                })
                .collect();

            let content = div()
                .v_flex()
                .w_full()
                .gap_3p5()
                .child(
                    div()
                        .v_flex()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(cx.theme().muted_foreground)
                                .child(t("账号备注")),
                        )
                        .child(Input::new(&edit_label_input)),
                )
                .child(
                    div()
                        .v_flex()
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .text_color(cx.theme().muted_foreground)
                                .child(t("账号专属配额与点火代理（可从设置页代理列表中选取）")),
                        )
                        .child(div().h_flex().flex_wrap().gap_1p5().children(pmode_btns))
                        .when(cur_pmode == "custom", |col| {
                            col.child(Input::new(&edit_proxy_input))
                        }),
                )
                .into_any_element();

            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_save = self.store.clone();
            let lbl_inp = edit_label_input.clone();
            let proxy_inp = edit_proxy_input.clone();

            return Some(views::modal_content_overlay(
                cx,
                "modal-edit-official-account",
                t("编辑官方账号"),
                Some(SharedString::from(subtitle)),
                px(560.),
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| {
                        s.editing_account_id = None;
                        cx.notify();
                    });
                },
                content,
                vec![
                    AppButton::new("official-modal-edit-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.editing_account_id = None;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    AppButton::new("official-modal-edit-save")
                        .primary()
                        .small()
                        .icon(IconName::Check)
                        .label(t("保存设置"))
                        .on_click(move |_, _, cx| {
                            let val = lbl_inp.read(cx).value().to_string();
                            let purl = proxy_inp.read(cx).value().to_string();
                            let target = acc.clone();
                            let pm = cur_pmode.clone();
                            st_save.update(cx, |s, cx| {
                                s.save_official_account_meta(target, val, pm, purl, cx);
                            });
                        })
                        .into_any_element(),
                ],
            ));
        }

        // 13. Codex 官方账号多选导出弹窗（支持保存文件与复制 JSON）
        if data.official_export_modal_open {
            let accounts = data
                .official_snapshot
                .as_ref()
                .map(|s| s.accounts.clone())
                .unwrap_or_default();
            let selected_ids = data.official_export_selected_ids.clone();
            let saving = data.official_export_saving;
            let total_count = accounts.len();
            let selected_count = accounts
                .iter()
                .filter(|a| selected_ids.contains(&a.id))
                .count();
            let all_ids: Vec<String> = accounts.iter().map(|a| a.id.clone()).collect();
            let all_ids_inv = all_ids.clone();

            let st_sel_all = self.store.clone();
            let st_sel_inv = self.store.clone();
            let st_sel_none = self.store.clone();
            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_copy = self.store.clone();
            let st_file = self.store.clone();

            let rows: Vec<AnyElement> = accounts
                .iter()
                .map(|acc| {
                    let checked = selected_ids.contains(&acc.id);
                    let id_chk = acc.id.clone();
                    let id_row = acc.id.clone();
                    let st_chk = self.store.clone();
                    let st_row = self.store.clone();
                    let plan_raw = acc
                        .plan_type
                        .as_deref()
                        .or_else(|| acc.quota.as_ref().and_then(|q| q.plan_type.as_deref()));
                    let plan_label = format_plan_display_name(plan_raw);
                    let custom_lbl = acc
                        .label
                        .as_ref()
                        .filter(|s| !s.trim().is_empty())
                        .cloned();

                    div()
                        .h_flex()
                        .w_full()
                        .items_center()
                        .gap_3()
                        .p_3()
                        .rounded(px(8.))
                        .bg(cx.theme().secondary.opacity(if checked { 0.4 } else { 0.2 }))
                        .border_1()
                        .border_color(if checked {
                            cx.theme().primary.opacity(0.5)
                        } else {
                            cx.theme().border
                        })
                        .child(
                            Checkbox::new(SharedString::from(format!(
                                "official-exp-chk-{}",
                                acc.id
                            )))
                            .checked(checked)
                            .on_change(move |_, _, cx| {
                                let id = id_chk.clone();
                                st_chk.update(cx, |s, cx| {
                                    if !s.official_export_selected_ids.remove(&id) {
                                        s.official_export_selected_ids.insert(id);
                                    }
                                    cx.notify();
                                });
                            }),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("official-exp-row-{}", acc.id)))
                                .h_flex()
                                .flex_1()
                                .min_w_0()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .cursor_pointer()
                                .on_click(move |_, _, cx| {
                                    let id = id_row.clone();
                                    st_row.update(cx, |s, cx| {
                                        if !s.official_export_selected_ids.remove(&id) {
                                            s.official_export_selected_ids.insert(id);
                                        }
                                        cx.notify();
                                    });
                                })
                                .child(
                                    div()
                                        .text_sm()
                                        .font_medium()
                                        .text_color(cx.theme().foreground)
                                        .child(acc.email.clone()),
                                )
                                .when(!plan_label.is_empty(), |r| {
                                    r.child(AppBadge::secondary(plan_label))
                                })
                                .when_some(custom_lbl, |r, lbl| r.child(AppBadge::outline(lbl)))
                                .when(acc.is_active, |r| r.child(AppBadge::good(t("当前生效")))),
                        )
                        .into_any_element()
                })
                .collect();

            let content = div()
                .v_flex()
                .w_full()
                .gap_3()
                .child(
                    div()
                        .h_flex()
                        .w_full()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(AppBadge::info(tf(
                            "已选 {0} / {1} 个账号",
                            &[&selected_count.to_string(), &total_count.to_string()],
                        )))
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1p5()
                                .child(
                                    AppButton::new("official-exp-sel-all")
                                        .outline()
                                        .small()
                                        .label(t("全选"))
                                        .on_click(move |_, _, cx| {
                                            let ids = all_ids.clone();
                                            st_sel_all.update(cx, |s, cx| {
                                                s.official_export_selected_ids =
                                                    ids.into_iter().collect();
                                                cx.notify();
                                            });
                                        }),
                                )
                                .child(
                                    AppButton::new("official-exp-sel-inv")
                                        .outline()
                                        .small()
                                        .label(t("反选"))
                                        .on_click(move |_, _, cx| {
                                            let ids = all_ids_inv.clone();
                                            st_sel_inv.update(cx, |s, cx| {
                                                let next = ids
                                                    .into_iter()
                                                    .filter(|id| {
                                                        !s.official_export_selected_ids.contains(id)
                                                    })
                                                    .collect();
                                                s.official_export_selected_ids = next;
                                                cx.notify();
                                            });
                                        }),
                                )
                                .child(
                                    AppButton::new("official-exp-sel-none")
                                        .outline()
                                        .small()
                                        .label(t("清空"))
                                        .on_click(move |_, _, cx| {
                                            st_sel_none.update(cx, |s, cx| {
                                                s.official_export_selected_ids.clear();
                                                cx.notify();
                                            });
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .v_flex()
                        .w_full()
                        .max_h(px(320.))
                        .overflow_y_scrollbar()
                        .gap_2()
                        .children(rows),
                )
                .into_any_element();

            return Some(views::modal_content_overlay(
                cx,
                "modal-export-official-accounts",
                t("导出 Codex 官方账号"),
                Some(SharedString::from(t(
                    "勾选需要导出的账号，可保存为本地 JSON 文件或复制到剪贴板。导出文件包含敏感令牌，请妥善保管。",
                ))),
                px(620.),
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| {
                        s.official_export_modal_open = false;
                        cx.notify();
                    });
                },
                content,
                vec![
                    AppButton::new("official-exp-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.official_export_modal_open = false;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    AppButton::new("official-exp-copy")
                        .secondary()
                        .small()
                        .disabled(selected_count == 0 || saving)
                        .icon(IconName::Copy)
                        .label(t("复制 JSON"))
                        .on_click(move |_, _, cx| {
                            st_copy
                                .update(cx, |s, cx| s.copy_selected_official_accounts(cx));
                        })
                        .into_any_element(),
                    AppButton::new("official-exp-file")
                        .primary()
                        .small()
                        .disabled(selected_count == 0 || saving)
                        .icon(IconName::Download)
                        .label(if saving {
                            t("正在导出…")
                        } else {
                            t("导出到文件")
                        })
                        .on_click(move |_, _, cx| {
                            st_file.update(cx, |s, cx| {
                                s.export_selected_official_accounts_to_file(cx)
                            });
                        })
                        .into_any_element(),
                ],
            ));
        }

        None
    }

    fn render_active_screen(&self, cx: &mut Context<Self>) -> AnyElement {
        let route = self.store.read(cx).route;
        match route {
            Route::PluginCenter => self.plugin_center_view.clone().into_any_element(),
            Route::Overview => views::overview::render_overview(&self.store, cx).into_any_element(),
            Route::OfficialAccounts => self.official_accounts_view.clone().into_any_element(),
            Route::GeminiAccounts => self.gemini_accounts_view.clone().into_any_element(),
            Route::GeminiEnhance => self.gemini_enhance_view.clone().into_any_element(),
            Route::GeminiMcp => self.gemini_mcp_view.clone().into_any_element(),
            Route::GeminiSkills => self.gemini_skills_view.clone().into_any_element(),
            Route::Lamplighter => self.lamplighter_view.clone().into_any_element(),
            Route::Relay => self.relay_view.clone().into_any_element(),
            Route::MultiLaunch => {
                views::multi_launch::render_multi_launch(&self.store, cx).into_any_element()
            }
            Route::Context => self.mcp_view.clone().into_any_element(),
            Route::Skills => self.skills_view.clone().into_any_element(),
            Route::Sessions => self.sessions_view.clone().into_any_element(),
            Route::Enhance => self.enhance_view.clone().into_any_element(),
            Route::UserScripts => {
                views::user_scripts::render_user_scripts(&self.store, cx).into_any_element()
            }
            Route::PluginMarket => self.plugin_market_view.clone().into_any_element(),
            Route::AgentCache => {
                views::agent_cache::render_agent_cache(&self.store, cx).into_any_element()
            }
            Route::Maintenance => self.maintenance_view.clone().into_any_element(),
            Route::About => views::about::render_about(&self.store, cx).into_any_element(),
            Route::Settings => self.settings_view.clone().into_any_element(),
            Route::RelayEnvironment => {
                views::relay_env::render_relay_environment(&self.store, cx).into_any_element()
            }
        }
    }
}

impl Render for ManagerShell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current_lang = self.store.read(cx).prefs.language;
        if current_lang != self.last_lang {
            self.last_lang = current_lang;
            self.rebuild_localized_views(window, cx);
        }
        let is_global_route = self.store.read(cx).route.is_global();
        let active_route = self.store.read(cx).route;
        let has_active_tool = !self.store.read(cx).active_tool.is_empty();
        let floating_toast = self.render_floating_toast(cx);
        let route_view_modal = match active_route {
            Route::PluginCenter => self
                .plugin_center_view
                .read(cx)
                .render_modal_overlay(&self.plugin_center_view, cx),
            Route::GeminiAccounts => self
                .gemini_accounts_view
                .read(cx)
                .render_modal_overlay(&self.gemini_accounts_view, cx),
            Route::GeminiMcp => self
                .gemini_mcp_view
                .read(cx)
                .render_modal_overlay(&self.gemini_mcp_view, cx),
            Route::GeminiSkills => self
                .gemini_skills_view
                .read(cx)
                .render_modal_overlay(&self.gemini_skills_view, cx),
            _ => None,
        };
        let confirm_modal = self.render_confirm_modal_overlay(cx);
        let canvas_bg = if cx.theme().is_dark() {
            cx.theme().background
        } else {
            hsla(220.0 / 360.0, 0.25, 0.968, 1.0)
        };

        div()
            .relative()
            .h_flex()
            .size_full()
            .bg(canvas_bg)
            .text_color(cx.theme().foreground)
            .child(self.render_application_rail(cx))
            .when(!is_global_route && has_active_tool, |root| {
                root.child(self.render_sidebar(cx))
            })
            .child(
                div()
                    .relative()
                    .v_flex()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .child(self.render_topbar(cx))
                    .child(
                        div()
                            .v_flex()
                            .flex_1()
                            .w_full()
                            .overflow_y_scrollbar()
                            .p_6()
                            .gap_4()
                            .child(self.render_active_screen(cx)),
                    )
                    .when_some(floating_toast, |pane, toast| pane.child(toast)),
            )
            .when_some(route_view_modal, |root, modal| root.child(modal))
            .when_some(confirm_modal, |root, modal| root.child(modal))
    }
}
