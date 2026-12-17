//! 通用标准服务商插件（`uiMode == "standard"`：Antigravity / Gemini / 第三方插件）
//! 启动目标探测、进程启停、免 TUN 隔离代理及插件自定义扩展卡片（如 Antigravity 设备指纹隔离保护）视图。

use std::collections::BTreeMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use swivox_backend::i18n::{Language, t};
use swivox_core::plugin_registry::installed_plugin_manifest;
use swivox_plugin_api::{LaunchTargetStatus, StandardCustomCard};

use crate::routes::Route;
use crate::store::{AppStore, PendingActionConfirm};
use crate::views::panel_card;
use crate::widgets::{AppBadge, AppButton};

pub struct GeminiEnhanceView {
    store: Entity<AppStore>,
    primary_path_input: Entity<InputState>,
    secondary_path_input: Entity<InputState>,
    proxy_url_input: Entity<InputState>,
    proxy_mode: String,
    hydrated_plugin_id: String,
    advanced_expanded: bool,
}

impl GeminiEnhanceView {
    pub fn new(store: Entity<AppStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let primary_path_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("留空使用自动探测的默认安装路径")));
        let secondary_path_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("留空使用自动探测的默认安装路径")));
        let proxy_url_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("http://127.0.0.1:7890"));

        cx.observe(&store, |_, _, cx| cx.notify()).detach();

        Self {
            store,
            primary_path_input,
            secondary_path_input,
            proxy_url_input,
            proxy_mode: "inherit".to_string(),
            hydrated_plugin_id: String::new(),
            advanced_expanded: false,
        }
    }

    fn hydrate_if_needed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (active_tool, snap_opt) = {
            let s = self.store.read(cx);
            (s.active_tool.clone(), s.std_plugin_snapshot.clone())
        };
        let Some(ws) = snap_opt.filter(|w| w.plugin_id == active_tool) else {
            return;
        };
        if self.hydrated_plugin_id == active_tool {
            return;
        }
        self.hydrated_plugin_id = active_tool.clone();
        self.proxy_mode = if ws.accounts.launch_proxy_mode.trim().is_empty() {
            "inherit".to_string()
        } else {
            ws.accounts.launch_proxy_mode.clone()
        };
        self.proxy_url_input.update(cx, |st, cx| {
            st.set_value(ws.accounts.launch_proxy_url.clone(), window, cx);
        });

        let manifest = installed_plugin_manifest(&active_tool);
        let keys: Vec<String> = manifest
            .as_ref()
            .map(|m| {
                m.features
                    .launch_targets
                    .iter()
                    .map(|t_spec| t_spec.key.clone())
                    .collect()
            })
            .unwrap_or_else(|| {
                ws.detect
                    .targets
                    .iter()
                    .map(|t_st| t_st.key.clone())
                    .collect()
            });

        let first_val = keys
            .first()
            .and_then(|k| ws.accounts.custom_paths_by_target.get(k))
            .cloned()
            .unwrap_or_default();
        let second_val = keys
            .get(1)
            .and_then(|k| ws.accounts.custom_paths_by_target.get(k))
            .cloned()
            .unwrap_or_default();

        self.primary_path_input
            .update(cx, |st, cx| st.set_value(first_val.clone(), window, cx));
        self.secondary_path_input
            .update(cx, |st, cx| st.set_value(second_val.clone(), window, cx));
        self.advanced_expanded =
            !first_val.trim().is_empty() || !second_val.trim().is_empty() || self.proxy_mode != "inherit";
    }

    fn persist_now(&self, cx: &mut Context<Self>) {
        let active_tool = self.store.read(cx).active_tool.clone();
        let manifest = installed_plugin_manifest(&active_tool);
        let keys: Vec<String> = manifest
            .as_ref()
            .map(|m| {
                m.features
                    .launch_targets
                    .iter()
                    .map(|t_spec| t_spec.key.clone())
                    .collect()
            })
            .unwrap_or_else(|| vec!["main".to_string()]);

        let mut custom_paths = BTreeMap::new();
        if let Some(k0) = keys.first() {
            custom_paths.insert(k0.clone(), self.primary_path_input.read(cx).value().to_string());
        }
        if let Some(k1) = keys.get(1) {
            custom_paths.insert(
                k1.clone(),
                self.secondary_path_input.read(cx).value().to_string(),
            );
        }
        let proxy_url = self.proxy_url_input.read(cx).value().to_string();
        let pm = self.proxy_mode.clone();
        self.store.update(cx, |s, cx| {
            s.save_standard_plugin_enhance(pm, proxy_url, custom_paths, cx);
        });
    }

    fn kv_row(cx: &App, label: String, val: String) -> Div {
        div()
            .h_flex()
            .w_full()
            .items_start()
            .justify_between()
            .gap_4()
            .py_1p5()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.5))
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_right()
                    .text_xs()
                    .font_semibold()
                    .text_color(cx.theme().foreground)
                    .child(val),
            )
    }

    fn render_custom_card(&self, cx: &App, card: &StandardCustomCard, lang: Language) -> Div {
        let title = if lang == Language::En && !card.title_en.is_empty() {
            card.title_en.clone()
        } else {
            card.title_zh.clone()
        };
        let subtitle = if lang == Language::En && !card.subtitle_en.is_empty() {
            card.subtitle_en.clone()
        } else {
            card.subtitle_zh.clone()
        };

        let badge_source = if lang == Language::En && !card.badges_en.is_empty() {
            &card.badges_en
        } else {
            &card.badges
        };
        let badges: Vec<AnyElement> = badge_source
            .iter()
            .map(|(lbl, tone)| {
                let display_lbl = if lang == Language::En && card.badges_en.is_empty() {
                    t(lbl)
                } else {
                    lbl.clone()
                };
                match tone.as_str() {
                    "good" => AppBadge::good(display_lbl).into_any_element(),
                    "warn" => AppBadge::warn(display_lbl).into_any_element(),
                    "bad" => AppBadge::bad(display_lbl).into_any_element(),
                    "info" => AppBadge::info(display_lbl).into_any_element(),
                    _ => AppBadge::secondary(display_lbl).into_any_element(),
                }
            })
            .collect();

        let row_source = if lang == Language::En && !card.info_rows_en.is_empty() {
            &card.info_rows_en
        } else {
            &card.info_rows
        };
        let rows: Vec<AnyElement> = row_source
            .iter()
            .map(|(k, v)| {
                let (dk, dv) = if lang == Language::En && card.info_rows_en.is_empty() {
                    (t(k), t(v))
                } else {
                    (k.clone(), v.clone())
                };
                Self::kv_row(cx, dk, dv).into_any_element()
            })
            .collect();

        let busy = self.store.read(cx).std_plugin_launch_pending;
        let actions: Vec<AnyElement> = card
            .actions
            .iter()
            .map(|act| {
                let lbl = if lang == Language::En && !act.label_en.is_empty() {
                    act.label_en.clone()
                } else {
                    act.label_zh.clone()
                };
                let aid = act.action_id.clone();
                let confirm_title = if lang == Language::En {
                    act.confirm_title_en
                        .clone()
                        .or_else(|| act.confirm_title_zh.clone())
                } else {
                    act.confirm_title_zh.clone()
                };
                let confirm_body = if lang == Language::En {
                    act.confirm_body_en
                        .clone()
                        .or_else(|| act.confirm_body_zh.clone())
                } else {
                    act.confirm_body_zh.clone()
                };
                let st = self.store.clone();
                let mut btn =
                    AppButton::new(SharedString::from(format!("std-cust-act-{}-{}", card.id, aid)))
                        .small()
                        .disabled(busy)
                        .label(lbl.clone());
                btn = match act.variant.as_str() {
                    "primary" => btn.primary(),
                    "danger" => btn.danger(),
                    "secondary" => btn.secondary(),
                    _ => btn.outline(),
                };
                btn.on_click(move |_, _, cx| {
                    let action_id = aid.clone();
                    if let (Some(ct), Some(cb)) = (confirm_title.clone(), confirm_body.clone()) {
                        let btn_lbl = lbl.clone();
                        st.update(cx, |s, cx| {
                            s.request_action_confirm(
                                PendingActionConfirm::CustomPluginAction {
                                    action_id,
                                    title: ct,
                                    body: cb,
                                    confirm_label: btn_lbl,
                                },
                                cx,
                            );
                        });
                    } else {
                        st.update(cx, |s, cx| {
                            s.invoke_standard_plugin_custom_action(action_id, None, cx);
                        });
                    }
                })
                .into_any_element()
            })
            .collect();

        panel_card(
            cx,
            div()
                .v_flex()
                .w_full()
                .gap_3()
                .child(
                    div()
                        .h_flex()
                        .flex_wrap()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .v_flex()
                                .flex_1()
                                .min_w(px(220.))
                                .gap_0p5()
                                .child(div().text_sm().font_semibold().child(title))
                                .when(!subtitle.is_empty(), |col| {
                                    col.child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(subtitle),
                                    )
                                }),
                        )
                        .child(div().h_flex().items_center().gap_2().children(badges)),
                )
                .when(!rows.is_empty(), |col| {
                    col.child(div().v_flex().w_full().children(rows))
                })
                .when(!actions.is_empty(), |col| {
                    col.child(
                        div()
                            .h_flex()
                            .flex_wrap()
                            .w_full()
                            .justify_end()
                            .gap_2()
                            .children(actions),
                    )
                }),
        )
    }
}

impl Render for GeminiEnhanceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.hydrate_if_needed(window, cx);
        let (active_tool, ws_opt, px_snap, pending, lang) = {
            let s = self.store.read(cx);
            (
                s.active_tool.clone(),
                s.std_plugin_snapshot
                    .clone()
                    .filter(|w| w.plugin_id == s.active_tool),
                s.network_proxy_snapshot.clone(),
                s.std_plugin_launch_pending,
                s.prefs.language,
            )
        };

        let manifest = installed_plugin_manifest(&active_tool);
        let targets: Vec<LaunchTargetStatus> = match &ws_opt {
            Some(ws) if !ws.detect.targets.is_empty() => ws.detect.targets.clone(),
            _ => manifest
                .as_ref()
                .map(|m| {
                    m.features
                        .launch_targets
                        .iter()
                        .map(|spec| LaunchTargetStatus {
                            key: spec.key.clone(),
                            label_zh: spec.label_zh.clone(),
                            label_en: spec.label_en.clone(),
                            found: false,
                            running: false,
                            path: None,
                            version: None,
                            pid: None,
                            extra_badge: None,
                            custom_path_value: String::new(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        };

        let target_cards: Vec<AnyElement> = targets
            .iter()
            .map(|tgt| {
                let lbl = if lang == Language::En && !tgt.label_en.is_empty() {
                    tgt.label_en.clone()
                } else {
                    tgt.label_zh.clone()
                };
                let tkey = tgt.key.clone();
                let tkey_stop = tgt.key.clone();
                let lbl_stop = lbl.clone();
                let lbl_restart = lbl.clone();
                let running = tgt.running;
                let eff_px = ws_opt
                    .as_ref()
                    .and_then(|w| w.accounts.effective_proxy_by_target.get(&tgt.key))
                    .cloned()
                    .unwrap_or_else(|| "system (direct)".to_string());

                let st_launch = self.store.clone();
                let st_stop = self.store.clone();

                panel_card(
                    cx,
                    div()
                        .v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            div()
                                .h_flex()
                                .flex_wrap()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(
                                    div()
                                        .h_flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_2()
                                        .child(div().text_base().font_semibold().child(lbl))
                                        .child(if tgt.running {
                                            AppBadge::good(t("运行中"))
                                        } else if tgt.found {
                                            AppBadge::secondary(t("未运行"))
                                        } else {
                                            AppBadge::bad(t("未检测到"))
                                        })
                                        .when_some(tgt.extra_badge.clone(), |r, b| {
                                            r.child(AppBadge::info(t(&b)))
                                        }),
                                )
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_2()
                                        .when(tgt.running, |r| {
                                            r.child(
                                                AppButton::new(SharedString::from(format!(
                                                    "std-enh-stop-{}",
                                                    tgt.key
                                                )))
                                                .outline()
                                                .small()
                                                .disabled(pending)
                                                .icon(IconName::PowerOff)
                                                .label(t("停止"))
                                                .on_click(move |_, _, cx| {
                                                    let tk = tkey_stop.clone();
                                                    let nm = lbl_stop.clone();
                                                    st_stop.update(cx, |s, cx| {
                                                        s.request_action_confirm(
                                                            PendingActionConfirm::StopStandardPluginTarget {
                                                                target: tk,
                                                                label: nm,
                                                            },
                                                            cx,
                                                        );
                                                    });
                                                }),
                                            )
                                        })
                                        .child({
                                            let btn = AppButton::new(SharedString::from(format!(
                                                "std-enh-launch-{}",
                                                tgt.key
                                            )))
                                            .small()
                                            .disabled(pending)
                                            .icon(if running {
                                                IconName::RotateCcw
                                            } else {
                                                IconName::Rocket
                                            })
                                            .label(if running {
                                                t("重启")
                                            } else {
                                                t("启动")
                                            });
                                            let btn = if running {
                                                btn.outline()
                                            } else {
                                                btn.primary()
                                            };
                                            btn.on_click(move |_, _, cx| {
                                                let tk = tkey.clone();
                                                let nm = lbl_restart.clone();
                                                st_launch.update(cx, |s, cx| {
                                                    if running {
                                                        s.request_action_confirm(
                                                            PendingActionConfirm::RestartStandardPluginTarget {
                                                                target: tk,
                                                                label: nm,
                                                                clean_conflict: false,
                                                            },
                                                            cx,
                                                        );
                                                    } else {
                                                        s.launch_standard_plugin_target_now(
                                                            tk, false, false, cx,
                                                        );
                                                    }
                                                });
                                            })
                                        }),
                                ),
                        )
                        .child(Self::kv_row(
                            cx,
                            t("检测路径"),
                            tgt.path
                                .clone()
                                .unwrap_or_else(|| t("未检测到默认安装路径")),
                        ))
                        .child(Self::kv_row(
                            cx,
                            t("客户端版本"),
                            tgt.version.clone().unwrap_or_else(|| "-".to_string()),
                        ))
                        .child(Self::kv_row(cx, t("当前生效免 TUN 代理"), t(&eff_px))),
                )
                .into_any_element()
            })
            .collect();

        let advanced_path_rows: Vec<AnyElement> = targets
            .iter()
            .take(2)
            .enumerate()
            .map(|(idx, tgt)| {
                let lbl = if lang == Language::En && !tgt.label_en.is_empty() {
                    tgt.label_en.clone()
                } else {
                    tgt.label_zh.clone()
                };
                let inp = if idx == 0 {
                    &self.primary_path_input
                } else {
                    &self.secondary_path_input
                };
                div()
                    .v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .child(format!("{lbl} · {}", t("自定义客户端路径（留空自动探测）"))),
                    )
                    .child(Input::new(inp))
                    .into_any_element()
            })
            .collect();

        let nodes = px_snap.config.nodes.clone();
        let proxy_slots = manifest
            .as_ref()
            .map(|m| m.features.proxy_slots.clone())
            .unwrap_or_default();

        let slot_rows: Vec<AnyElement> = proxy_slots
            .into_iter()
            .map(|slot_spec| {
                let cur_sel = match slot_spec.slot.as_str() {
                    "codex" => px_snap.config.clients.codex.clone(),
                    "codex_ignition" => px_snap.config.clients.codex_ignition.clone(),
                    "antigravity_desktop" => px_snap.config.clients.antigravity_desktop.clone(),
                    "antigravity_ide" => px_snap.config.clients.antigravity_ide.clone(),
                    "antigravity_ignition" => px_snap.config.clients.antigravity_ignition.clone(),
                    "gemini_app" => px_snap.config.clients.gemini_app.clone(),
                    "gemini_ignition" => px_snap.config.clients.gemini_ignition.clone(),
                    other => px_snap
                        .config
                        .clients
                        .extra_clients
                        .get(other)
                        .cloned()
                        .unwrap_or_else(|| "system".to_string()),
                };
                let slot_lbl = if lang == Language::En && !slot_spec.label_en.is_empty() {
                    slot_spec.label_en
                } else {
                    slot_spec.label_zh
                };
                let slot_key = slot_spec.slot;
                let mut opts = vec![
                    ("system".to_string(), t("跟随系统代理")),
                    ("app".to_string(), t("跟随本程序")),
                    ("direct".to_string(), t("强制直连")),
                ];
                for n in &nodes {
                    opts.push((format!("node:{}", n.id), n.name.clone()));
                }
                let btns: Vec<AnyElement> = opts
                    .into_iter()
                    .map(|(sel, lbl)| {
                        let selected = cur_sel == sel;
                        let st = self.store.clone();
                        let sk = slot_key.clone();
                        let b = AppButton::new(SharedString::from(format!(
                            "std-enh-px-{sk}-{sel}"
                        )))
                        .small()
                        .label(lbl);
                        let b = if selected { b.selected(true) } else { b.outline() };
                        b.on_click(move |_, _, cx| {
                            let next_sel = sel.clone();
                            let target_slot = sk.clone();
                            st.update(cx, |s, cx| {
                                s.update_self_or_client_proxy_assignment_by_key(
                                    &target_slot,
                                    next_sel,
                                    cx,
                                );
                            });
                        })
                        .into_any_element()
                    })
                    .collect();

                div()
                    .v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(div().text_xs().font_medium().child(slot_lbl))
                    .child(div().h_flex().flex_wrap().gap_1p5().children(btns))
                    .into_any_element()
            })
            .collect();

        let custom_cards: Vec<AnyElement> = ws_opt
            .as_ref()
            .map(|w| {
                w.accounts
                    .custom_cards
                    .iter()
                    .map(|c| self.render_custom_card(cx, c, lang).into_any_element())
                    .collect()
            })
            .unwrap_or_default();

        let cur_mode = self.proxy_mode.clone();
        let adv_open = self.advanced_expanded;
        let ent_adv_toggle = cx.entity();
        let ent_inh = cx.entity();
        let ent_dir = cx.entity();
        let ent_cus = cx.entity();
        let ent_save = cx.entity();
        let st_goto_settings = self.store.clone();

        div()
            .v_flex()
            .w_full()
            .gap_4()
            .children(target_cards)
            .children(custom_cards)
            .child(panel_card(
                cx,
                div()
                    .v_flex()
                    .w_full()
                    .gap_3p5()
                    .child(
                        div()
                            .h_flex()
                            .flex_wrap()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .v_flex()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_semibold()
                                            .child(t("客户端代理分配")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(t("点选代理池节点即时生效，无需额外保存")),
                                    ),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        AppButton::new("std-enh-toggle-adv")
                                            .outline()
                                            .small()
                                            .label(if adv_open {
                                                t("收起高级选项")
                                            } else {
                                                t("高级路径与代理覆盖")
                                            })
                                            .on_click(move |_, _, cx| {
                                                ent_adv_toggle.update(cx, |v, cx| {
                                                    v.advanced_expanded = !v.advanced_expanded;
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                    .child(
                                        AppButton::new("std-enh-goto-proxy-pool")
                                            .outline()
                                            .small()
                                            .icon(IconName::Settings)
                                            .label(t("管理代理池"))
                                            .on_click(move |_, _, cx| {
                                                st_goto_settings
                                                    .update(cx, |s, cx| s.navigate(Route::Settings, cx));
                                            }),
                                    ),
                            ),
                    )
                    .children(slot_rows)
                    .when(adv_open, |col| {
                        col.child(
                            div()
                                .v_flex()
                                .w_full()
                                .gap_3()
                                .pt_3()
                                .border_t_1()
                                .border_color(cx.theme().border.opacity(0.6))
                                .children(advanced_path_rows)
                                .child(
                                    div()
                                        .v_flex()
                                        .w_full()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_medium()
                                                .child(t("插件级启动代理覆盖模式")),
                                        )
                                        .child(
                                            div()
                                                .h_flex()
                                                .flex_wrap()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    AppButton::new("std-enh-pm-inherit")
                                                        .small()
                                                        .label(t("跟随代理池分配"))
                                                        .map(|b| {
                                                            if cur_mode == "inherit" {
                                                                b.selected(true)
                                                            } else {
                                                                b.outline()
                                                            }
                                                        })
                                                        .on_click(move |_, _, cx| {
                                                            ent_inh.update(cx, |v, cx| {
                                                                v.proxy_mode = "inherit".to_string();
                                                                cx.notify();
                                                            });
                                                        }),
                                                )
                                                .child(
                                                    AppButton::new("std-enh-pm-direct")
                                                        .small()
                                                        .label(t("强制直连"))
                                                        .map(|b| {
                                                            if cur_mode == "direct" {
                                                                b.selected(true)
                                                            } else {
                                                                b.outline()
                                                            }
                                                        })
                                                        .on_click(move |_, _, cx| {
                                                            ent_dir.update(cx, |v, cx| {
                                                                v.proxy_mode = "direct".to_string();
                                                                cx.notify();
                                                            });
                                                        }),
                                                )
                                                .child(
                                                    AppButton::new("std-enh-pm-custom")
                                                        .small()
                                                        .label(t("自定义启动代理"))
                                                        .map(|b| {
                                                            if cur_mode == "custom" {
                                                                b.selected(true)
                                                            } else {
                                                                b.outline()
                                                            }
                                                        })
                                                        .on_click(move |_, _, cx| {
                                                            ent_cus.update(cx, |v, cx| {
                                                                v.proxy_mode = "custom".to_string();
                                                                cx.notify();
                                                            });
                                                        }),
                                                ),
                                        )
                                        .when(cur_mode == "custom", |inner| {
                                            inner.child(Input::new(&self.proxy_url_input))
                                        }),
                                )
                                .child(
                                    div().h_flex().w_full().justify_end().child(
                                        AppButton::new("std-enh-save-btn")
                                            .primary()
                                            .small()
                                            .icon(IconName::Check)
                                            .label(t("保存路径与代理设置"))
                                            .on_click(move |_, _, cx| {
                                                ent_save.update(cx, |v, cx| v.persist_now(cx));
                                            }),
                                    ),
                                ),
                        )
                    }),
            ))
    }
}
