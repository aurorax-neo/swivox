//! `/Applications/Gemini.app` 启动路径、内置 Code Mode (`Helpers/agy`) 状态与免 TUN 进程级隔离代理视图。

use gpui_kit::assets::IconName;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use swivox_backend::i18n::t;

use crate::routes::Route;
use crate::store::{AppStore, PendingActionConfirm};
use crate::views::panel_card;
use crate::widgets::{AppBadge, AppButton};

pub struct GeminiEnhanceView {
    store: Entity<AppStore>,
    app_path_input: Entity<InputState>,
    proxy_url_input: Entity<InputState>,
    proxy_mode: String,
    hydrated: bool,
}

impl GeminiEnhanceView {
    pub fn new(store: Entity<AppStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let snap = store.read(cx).gemini_snapshot.clone();
        let hydrated = snap.is_some();
        let proxy_mode = snap
            .as_ref()
            .map(|s| s.state.launch_proxy_mode.clone())
            .unwrap_or_else(|| "inherit".to_string());
        let init_app_path = snap
            .as_ref()
            .map(|s| s.state.custom_app_path.clone())
            .unwrap_or_default();
        let init_proxy = snap
            .as_ref()
            .map(|s| s.state.launch_proxy_url.clone())
            .unwrap_or_default();

        let app_path_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx)
                .placeholder(t("留空自动探测 /Applications/Gemini.app 或 ~/Applications/Gemini.app"));
            st.set_value(init_app_path, window, cx);
            st
        });
        let proxy_url_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("http://127.0.0.1:7890");
            st.set_value(init_proxy, window, cx);
            st
        });

        cx.observe(&store, |_, _, cx| cx.notify()).detach();

        Self {
            store,
            app_path_input,
            proxy_url_input,
            proxy_mode,
            hydrated,
        }
    }

    fn hydrate_from_snapshot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.hydrated {
            return;
        }
        let Some(snap) = self.store.read(cx).gemini_snapshot.clone() else {
            return;
        };
        self.proxy_mode = snap.state.launch_proxy_mode.clone();
        self.app_path_input.update(cx, |st, cx| {
            st.set_value(snap.state.custom_app_path.clone(), window, cx);
        });
        self.proxy_url_input.update(cx, |st, cx| {
            st.set_value(snap.state.launch_proxy_url.clone(), window, cx);
        });
        self.hydrated = true;
    }

    fn persist_now(&self, cx: &mut Context<Self>) {
        let custom_path = self.app_path_input.read(cx).value().to_string();
        let proxy_url = self.proxy_url_input.read(cx).value().to_string();
        let pm = self.proxy_mode.clone();
        self.store.update(cx, |s, cx| {
            s.save_gemini_enhance(custom_path, pm, proxy_url, cx);
        });
    }

    fn kv_row(cx: &App, label: String, val: String) -> Div {
        div()
            .h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_3()
            .py_1p5()
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.5))
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(
                div()
                    .text_xs()
                    .font_semibold()
                    .truncate()
                    .text_color(cx.theme().foreground)
                    .child(val),
            )
    }
}

impl Render for GeminiEnhanceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.hydrate_from_snapshot(window, cx);
        let (snap, px_snap, pending) = {
            let s = self.store.read(cx);
            (
                s.gemini_snapshot.clone(),
                s.network_proxy_snapshot.clone(),
                s.gemini_launch_pending,
            )
        };

        let found = snap.as_ref().is_some_and(|s| s.installation.found);
        let running = snap.as_ref().is_some_and(|s| s.installation.running);
        let agy_running = snap
            .as_ref()
            .is_some_and(|s| s.installation.code_mode_agy_running);
        let bundle_path = snap
            .as_ref()
            .and_then(|s| s.installation.bundle_path.clone())
            .unwrap_or_else(|| t("未检测到 /Applications/Gemini.app"));
        let version = snap
            .as_ref()
            .and_then(|s| s.installation.version.clone())
            .unwrap_or_else(|| "-".to_string());
        let bundle_id = snap
            .as_ref()
            .and_then(|s| s.installation.bundle_id.clone())
            .unwrap_or_else(|| "com.google.GeminiMacOS".to_string());
        let agy_path = snap
            .as_ref()
            .and_then(|s| s.installation.agy_helper_path.clone())
            .unwrap_or_else(|| "-".to_string());
        let dot_gemini = snap
            .as_ref()
            .map(|s| s.dot_gemini_dir.clone())
            .unwrap_or_else(|| "~/.gemini".to_string());
        let eff_app_proxy = snap
            .as_ref()
            .and_then(|s| s.effective_launch_proxy.clone())
            .unwrap_or_else(|| px_snap.effective_gemini_app.clone());
        let eff_ig_proxy = px_snap.effective_gemini_ignition.clone();
        let nodes = px_snap.config.nodes.clone();

        let build_slot_btns = |slot: &'static str, cur_sel: &str| -> Vec<AnyElement> {
            let mut opts = vec![
                ("system".to_string(), t("跟随系统代理")),
                ("app".to_string(), t("跟随本程序")),
                ("direct".to_string(), t("强制直连")),
            ];
            for n in &nodes {
                opts.push((format!("node:{}", n.id), n.name.clone()));
            }
            opts.into_iter()
                .map(|(sel, lbl)| {
                    let selected = cur_sel == sel;
                    let st = self.store.clone();
                    let b =
                        AppButton::new(SharedString::from(format!("gem-enh-px-{slot}-{sel}")))
                            .small()
                            .label(lbl);
                    let b = if selected { b.selected(true) } else { b.outline() };
                    b.on_click(move |_, _, cx| {
                        let next_sel = sel.clone();
                        st.update(cx, |s, cx| {
                            s.update_self_or_client_proxy_assignment(slot, next_sel, cx);
                        });
                    })
                    .into_any_element()
                })
                .collect()
        };

        let app_slot_btns = build_slot_btns("gemini_app", &px_snap.config.clients.gemini_app);
        let ig_slot_btns =
            build_slot_btns("gemini_ignition", &px_snap.config.clients.gemini_ignition);

        let st_launch = self.store.clone();
        let st_stop = self.store.clone();
        let st_goto_settings = self.store.clone();
        let ent_save = cx.entity();

        div()
            .v_flex()
            .w_full()
            .gap_4()
            // 1. Gemini.app 与内置 Code Mode 运行状态卡片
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
                            .gap_3()
                            .child(
                                div()
                                    .v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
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
                                                    .child("Google Gemini macOS & Code Mode"),
                                            )
                                            .child(if running {
                                                AppBadge::good(t("Gemini 运行中"))
                                            } else if found {
                                                AppBadge::secondary(t("Gemini 未运行"))
                                            } else {
                                                AppBadge::bad(t("未检测到"))
                                            })
                                            .when(agy_running, |r| {
                                                r.child(AppBadge::good("Code Mode (agy) 运行中"))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(t("通过 Swivox 启动 Gemini.app 时，会在进程环境注入 HTTP_PROXY / HTTPS_PROXY / ALL_PROXY / GRPC_ADDRESS_HTTP_PROXY，无需开启系统全局代理或 TUN 模式")),
                                    ),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .when(running || agy_running, |r| {
                                        r.child(
                                            AppButton::new("gem-enh-stop")
                                                .danger()
                                                .small()
                                                .disabled(pending)
                                                .icon(IconName::PowerOff)
                                                .label(t("停止 Gemini"))
                                                .on_click(move |_, _, cx| {
                                                    st_stop.update(cx, |s, cx| {
                                                        s.request_action_confirm(
                                                            PendingActionConfirm::StopGemini,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                        )
                                    })
                                    .child(
                                        AppButton::new("gem-enh-launch")
                                            .primary()
                                            .small()
                                            .disabled(pending || !found)
                                            .icon(IconName::Rocket)
                                            .label(if running {
                                                t("重启 Gemini")
                                            } else {
                                                t("启动 Gemini")
                                            })
                                            .on_click(move |_, _, cx| {
                                                st_launch.update(cx, |s, cx| {
                                                    if running {
                                                        s.request_action_confirm(
                                                            PendingActionConfirm::RestartGemini,
                                                            cx,
                                                        );
                                                    } else {
                                                        s.launch_gemini_app_now(false, cx);
                                                    }
                                                });
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .v_flex()
                            .w_full()
                            .child(Self::kv_row(cx, t("应用包路径"), bundle_path))
                            .child(Self::kv_row(cx, "Bundle ID".to_string(), bundle_id))
                            .child(Self::kv_row(cx, t("客户端版本"), version))
                            .child(Self::kv_row(
                                cx,
                                "Code Mode Runtime (Helpers/agy)".to_string(),
                                agy_path,
                            ))
                            .child(Self::kv_row(
                                cx,
                                t("共享配置与凭据目录"),
                                dot_gemini,
                            )),
                    )
                    .child(
                        div()
                            .h_flex()
                            .flex_wrap()
                            .w_full()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w(px(260.)).child(Input::new(&self.app_path_input)))
                            .child(
                                AppButton::new("gem-enh-save-path")
                                    .primary()
                                    .small()
                                    .icon(IconName::Check)
                                    .label(t("保存路径"))
                                    .on_click(move |_, _, cx| {
                                        ent_save.update(cx, |v, cx| v.persist_now(cx));
                                    }),
                            ),
                    ),
            ))
            // 2. 免 TUN 客户端代理隔离分配（对接全局代理池）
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
                            .gap_3()
                            .child(
                                div()
                                    .v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_base()
                                            .font_semibold()
                                            .child(t("Gemini 免 TUN 隔离代理路由")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(t("独立控制 Gemini.app 启动及点灯人额度轮询的网络出口，与 Codex、Antigravity 完全物理隔离")),
                                    ),
                            )
                            .child(
                                AppButton::new("gem-enh-goto-proxy-pool")
                                    .outline()
                                    .small()
                                    .icon(IconName::Settings)
                                    .label(t("管理全局代理节点池"))
                                    .on_click(move |_, _, cx| {
                                        st_goto_settings.update(cx, |s, cx| {
                                            s.navigate(Route::Settings, cx);
                                        });
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .v_flex()
                            .w_full()
                            .gap_2()
                            .p_3p5()
                            .rounded(px(10.))
                            .bg(cx.theme().secondary.opacity(0.24))
                            .border_1()
                            .border_color(cx.theme().border)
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
                                            .text_xs()
                                            .font_semibold()
                                            .child(t("Gemini.app 启动与自动刷新（OAuth / 配额）")),
                                    )
                                    .child(AppBadge::info(format!(
                                        "{}: {eff_app_proxy}",
                                        t("生效")
                                    ))),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .children(app_slot_btns),
                            ),
                    )
                    .child(
                        div()
                            .v_flex()
                            .w_full()
                            .gap_2()
                            .p_3p5()
                            .rounded(px(10.))
                            .bg(cx.theme().secondary.opacity(0.24))
                            .border_1()
                            .border_color(cx.theme().border)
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
                                            .text_xs()
                                            .font_semibold()
                                            .child(t("Gemini 点灯人独立额度轮询")),
                                    )
                                    .child(AppBadge::info(format!(
                                        "{}: {eff_ig_proxy}",
                                        t("生效")
                                    ))),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .children(ig_slot_btns),
                            ),
                    ),
            ))
    }
}
