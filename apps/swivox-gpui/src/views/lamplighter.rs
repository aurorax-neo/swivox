//! Lamplighter（点灯人）原生 GPUI 管理视图：已支持客户端（Codex / Antigravity）额度卡片、5h 自动点火计划与立即点火、额度变化趋势柱线图、事件流与完整推送/MCP 设置。

use chrono::{Local, TimeZone};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use swivox_backend::i18n::{t, tf};
use swivox_core::lamplighter::{
    HistorySeries, LamplighterConfig, MonitoredGroupView, generate_mcp_bearer_key,
};

use crate::routes::Route;
use crate::store::AppStore;
use crate::views::panel_card;
use crate::widgets::{AppBadge, AppButton};

pub struct LamplighterView {
    store: Entity<AppStore>,
    bark_url_input: Entity<InputState>,
    webhook_url_input: Entity<InputState>,
    poll_secs_input: Entity<InputState>,
    start_hour_input: Entity<InputState>,
    end_hour_input: Entity<InputState>,
    end_grace_input: Entity<InputState>,
    notice_th_input: Entity<InputState>,
    low_th_input: Entity<InputState>,
    crit_th_input: Entity<InputState>,
    mcp_listen_input: Entity<InputState>,
    draft_cfg: LamplighterConfig,
    last_client_id: String,
    last_config_version: u64,
    /// 快照到达并写入表单后才视为已水合；此前保存会以磁盘上的真实配置为底，
    /// 不能把默认值（空 Bark/Webhook、默认阈值）写回覆盖用户配置。
    hydrated: bool,
}

impl LamplighterView {
    pub fn new(store: Entity<AppStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hydrated = store.read(cx).lamplighter_snapshot.is_some();
        let (draft_cfg, init_client_id, init_cfg_version) = {
            let s = store.read(cx);
            (
                s.lamplighter_snapshot
                    .as_ref()
                    .map(|snap| snap.config.clone())
                    .unwrap_or_default(),
                s.active_lamplighter_client_id(),
                s.lamplighter_config_version,
            )
        };
        let init_client_ig = draft_cfg.ignition_for_client(&init_client_id);

        let init_bark = draft_cfg.bark_url.clone();
        let init_wh = draft_cfg.webhook.url.clone();
        let init_poll = draft_cfg.poll_interval_seconds.to_string();
        let init_sh = init_client_ig.start_hour.to_string();
        let init_eh = init_client_ig.end_hour.to_string();
        let init_eg = init_client_ig.end_grace_minutes.to_string();
        let init_nth = format!("{:.0}", draft_cfg.notice_threshold);
        let init_lth = format!("{:.0}", draft_cfg.low_threshold);
        let init_cth = format!("{:.0}", draft_cfg.critical_threshold);
        let init_mcp = draft_cfg.mcp_listen.clone();

        let bark_url_input = cx.new(|cx| {
            let mut st =
                InputState::new(window, cx).placeholder("https://api.day.app/your_device_key");
            st.set_value(init_bark, window, cx);
            st
        });
        let webhook_url_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx)
                .placeholder("https://open.feishu.cn/open-apis/bot/v2/hook/...");
            st.set_value(init_wh, window, cx);
            st
        });
        let poll_secs_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("300");
            st.set_value(init_poll, window, cx);
            st
        });
        let start_hour_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("7");
            st.set_value(init_sh, window, cx);
            st
        });
        let end_hour_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("22");
            st.set_value(init_eh, window, cx);
            st
        });
        let end_grace_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("30");
            st.set_value(init_eg, window, cx);
            st
        });
        let notice_th_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("50");
            st.set_value(init_nth, window, cx);
            st
        });
        let low_th_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("20");
            st.set_value(init_lth, window, cx);
            st
        });
        let crit_th_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("10");
            st.set_value(init_cth, window, cx);
            st
        });
        let mcp_listen_input = cx.new(|cx| {
            let mut st = InputState::new(window, cx).placeholder("127.0.0.1:58318");
            st.set_value(init_mcp, window, cx);
            st
        });

        cx.observe(&store, |_, _, cx| cx.notify()).detach();

        Self {
            store,
            bark_url_input,
            webhook_url_input,
            poll_secs_input,
            start_hour_input,
            end_hour_input,
            end_grace_input,
            notice_th_input,
            low_th_input,
            crit_th_input,
            mcp_listen_input,
            draft_cfg,
            last_client_id: init_client_id,
            last_config_version: init_cfg_version,
            hydrated,
        }
    }

    fn hydrate_inputs(&mut self, cfg: LamplighterConfig, client_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let ig = cfg.ignition_for_client(client_id).clone();
        let values = [
            (&self.bark_url_input, cfg.bark_url.clone()),
            (&self.webhook_url_input, cfg.webhook.url.clone()),
            (&self.poll_secs_input, cfg.poll_interval_seconds.to_string()),
            (&self.start_hour_input, ig.start_hour.to_string()),
            (&self.end_hour_input, ig.end_hour.to_string()),
            (&self.end_grace_input, ig.end_grace_minutes.to_string()),
            (&self.notice_th_input, format!("{:.0}", cfg.notice_threshold)),
            (&self.low_th_input, format!("{:.0}", cfg.low_threshold)),
            (&self.crit_th_input, format!("{:.0}", cfg.critical_threshold)),
            (&self.mcp_listen_input, cfg.mcp_listen.clone()),
        ];
        for (input, value) in values {
            input.update(cx, |state, cx| state.set_value(value, window, cx));
        }
        self.draft_cfg = cfg;
        self.hydrated = true;
    }

    fn collect_config_from_inputs(&mut self, cx: &App) -> LamplighterConfig {
        let client_id = self.store.read(cx).active_lamplighter_client_id();
        if !self.hydrated {
            // 表单尚未拿到快照：以磁盘配置为底，避免把默认值写回。
            self.draft_cfg = swivox_core::lamplighter::store::load_config();
        }
        let mut cfg = self.draft_cfg.clone();
        cfg.bark_url = self.bark_url_input.read(cx).value().to_string();
        cfg.webhook.url = self.webhook_url_input.read(cx).value().to_string();
        if let Ok(v) = self.poll_secs_input.read(cx).value().trim().parse::<u64>() {
            cfg.poll_interval_seconds = v;
        }
        {
            let cig = cfg.ignition_for_client_mut(&client_id);
            if let Ok(v) = self.start_hour_input.read(cx).value().trim().parse::<u8>() {
                cig.start_hour = v;
            }
            if let Ok(v) = self.end_hour_input.read(cx).value().trim().parse::<u8>() {
                cig.end_hour = v;
            }
            if let Ok(v) = self.end_grace_input.read(cx).value().trim().parse::<u16>() {
                cig.end_grace_minutes = v;
            }
        }
        if let Ok(v) = self.notice_th_input.read(cx).value().trim().parse::<f64>() {
            cfg.notice_threshold = v;
        }
        if let Ok(v) = self.low_th_input.read(cx).value().trim().parse::<f64>() {
            cfg.low_threshold = v;
        }
        if let Ok(v) = self.crit_th_input.read(cx).value().trim().parse::<f64>() {
            cfg.critical_threshold = v;
        }
        cfg.mcp_listen = self.mcp_listen_input.read(cx).value().to_string();
        cfg.normalize();
        self.draft_cfg = cfg.clone();
        cfg
    }

    fn format_clock(epoch: Option<i64>) -> String {
        let Some(ts) = epoch.filter(|v| *v > 0) else {
            return "-".to_string();
        };
        Local
            .timestamp_opt(ts, 0)
            .single()
            .map(|dt| dt.format("%m/%d %H:%M").to_string())
            .unwrap_or_else(|| "-".to_string())
    }

    fn redact_email(email: &str, hide: bool) -> String {
        if !hide {
            return email.to_string();
        }
        let local = email.split('@').next().unwrap_or(email);
        let chars: Vec<char> = local.chars().collect();
        let tail: String = if chars.len() <= 2 {
            chars.into_iter().collect()
        } else {
            chars[chars.len() - 2..].iter().collect()
        };
        format!("***{tail}")
    }

    fn render_group_card(
        &self,
        grp: &MonitoredGroupView,
        hide_emails: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let igniting = self
            .store
            .read(cx)
            .lamplighter_igniting_key
            .as_deref()
            == Some(grp.group_key.as_str());
        let store_ig = self.store.clone();
        let gkey = grp.group_key.clone();

        let bars: Vec<AnyElement> = grp
            .windows
            .iter()
            .map(|w| {
                let pct = w.remaining_percent.clamp(0.0, 100.0);
                let color = if pct <= 15.0 {
                    cx.theme().danger
                } else if pct <= 45.0 {
                    cx.theme().warning
                } else {
                    cx.theme().success
                };
                div()
                    .v_flex()
                    .flex_1()
                    .min_w(px(180.))
                    .gap_1()
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .child(format!(
                                        "{}  {}",
                                        w.short_label,
                                        swivox_core::lamplighter::notify::format_remaining_pct_label(
                                            pct
                                        )
                                    )),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(Self::format_clock(w.reset_at)),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(6.))
                            .rounded_full()
                            .bg(cx.theme().secondary)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .w(relative((pct / 100.0) as f32))
                                    .bg(color),
                            ),
                    )
                    .into_any_element()
            })
            .collect();

        let ig_status = if !grp.ignite_supported {
            t("周期自动切换，无需点火")
        } else if grp.seven_day_exhausted {
            t("7 天额度已用完，暂停自动点火")
        } else if let Some(ref reason) = grp.paused_reason {
            format!("{}: {reason}", t("熔断保护"))
        } else if let Some(next_at) = grp.next_ignition_at {
            format!("{}: {}", t("下次自动点火"), Self::format_clock(Some(next_at)))
        } else {
            t("自动点火未开启")
        };

        div()
            .v_flex()
            .w_full()
            .gap_3()
            .p_4()
            .rounded(px(10.))
            .bg(cx.theme().background)
            .border_1()
            .border_color(cx.theme().border)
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
                            .flex_1()
                            .min_w(px(200.))
                            .items_center()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .child(grp.display_label.clone()),
                            )
                            .when(!grp.plan_name.is_empty(), |r| {
                                r.child(AppBadge::info(grp.plan_name.clone()))
                            })
                            .when((grp.weight - 1.0).abs() > 0.01, |r| {
                                r.child(AppBadge::new(format!("×{}", grp.weight)))
                            })
                            .child(AppBadge::outline(format!(
                                "{}: {}",
                                t("代理"),
                                grp.effective_proxy
                            )))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(Self::redact_email(&grp.account_email, hide_emails)),
                            ),
                    )
                    .when(grp.ignite_supported, |row| {
                        let g_disp = grp.display_label.clone();
                        let g_proxy = grp.effective_proxy.clone();
                        row.child(
                            AppButton::new(SharedString::from(format!(
                                "ll-ignite-{}",
                                grp.group_key
                            )))
                            .outline()
                            .small()
                            .disabled(igniting)
                            .icon(IconName::Zap)
                            .label(if igniting {
                                t("点火中...")
                            } else {
                                t("立即点火")
                            })
                            .on_click(move |_, _, cx| {
                                let k = gkey.clone();
                                let disp = g_disp.clone();
                                let px_lbl = g_proxy.clone();
                                store_ig.update(cx, |s, cx| {
                                    s.request_action_confirm(
                                        crate::store::PendingActionConfirm::ManualIgniteLamplighter {
                                            group_key: k,
                                            display_label: disp,
                                            effective_proxy: px_lbl,
                                        },
                                        cx,
                                    )
                                });
                            }),
                        )
                    }),
            )
            .child(if bars.is_empty() {
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t("等待首次主动轮询或点击右上角「刷新当前客户端」读取配额"))
                    .into_any_element()
            } else {
                div()
                    .h_flex()
                    .flex_wrap()
                    .w_full()
                    .gap_4()
                    .children(bars)
                    .into_any_element()
            })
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
                            .text_color(cx.theme().muted_foreground)
                            .child(ig_status),
                    )
                    .when(grp.ignite_supported, |row| {
                        row.when_some(grp.last_ignition_model.as_ref(), |r, m| {
                            r.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!(
                                        "{}: {} ({})",
                                        t("最近点火"),
                                        m,
                                        Self::format_clock(grp.last_ignition_at)
                                    )),
                            )
                        })
                    }),
            )
    }

    fn history_window_filter_label(window_id: &str) -> String {
        match window_id {
            "all" => t("全部窗口"),
            "five-hour" => t("5 小时窗口"),
            "seven-day" => t("7 天窗口"),
            other => {
                if let Some(hrs) = other
                    .strip_prefix("window-")
                    .and_then(|s| s.strip_suffix('h'))
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|h| *h > 0)
                {
                    if hrs >= 24 && hrs % 24 == 0 {
                        return tf("{0} 天窗口", &[&(hrs / 24).to_string()]);
                    }
                    return tf("{0} 小时窗口", &[&hrs.to_string()]);
                }
                other.to_string()
            }
        }
    }

    fn history_window_short_label(window_id: &str) -> String {
        swivox_core::lamplighter::providers::window_reading_labels_for_id(window_id).0
    }

    fn render_history_chart(cx: &App, series: &[HistorySeries], window_filter: &str) -> Div {
        let filtered: Vec<&HistorySeries> = if window_filter == "all" {
            series.iter().collect()
        } else {
            series
                .iter()
                .filter(|s| s.window_id == window_filter)
                .collect()
        };

        if filtered.is_empty() {
            return panel_card(
                cx,
                div()
                    .v_flex()
                    .w_full()
                    .py_8()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .child(t("暂无额度历史采样数据")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(t("每次主动轮询或经过本地协议代理的请求都会自动记录额度曲线样本。")),
                    ),
            );
        }

        let rows: Vec<AnyElement> = filtered
            .into_iter()
            .map(|ser| {
                // 取最近最多 36 个采样点渲染等宽柱状趋势条
                let len = ser.points.len();
                let slice = if len > 36 {
                    &ser.points[len - 36..]
                } else {
                    &ser.points[..]
                };
                let latest = slice.last().map(|p| p.remaining).unwrap_or(0.0);
                let bars: Vec<AnyElement> = slice
                    .iter()
                    .map(|pt| {
                        let h_pct = (pt.remaining.clamp(2.0, 100.0) / 100.0) as f32;
                        let col = if pt.remaining <= 15.0 {
                            cx.theme().danger
                        } else if pt.remaining <= 45.0 {
                            cx.theme().warning
                        } else {
                            cx.theme().primary
                        };
                        div()
                            .flex_1()
                            .h_full()
                            .flex()
                            .items_end()
                            .child(
                                div()
                                    .w_full()
                                    .h(relative(h_pct))
                                    .rounded(px(2.))
                                    .bg(col.opacity(0.85)),
                            )
                            .into_any_element()
                    })
                    .collect();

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
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .child(format!(
                                        "{} ({})",
                                        ser.label,
                                        Self::history_window_short_label(&ser.window_id)
                                    )),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(cx.theme().primary)
                                    .child(format!("{}: {:.1}%", t("最新剩余"), latest)),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .h(px(76.))
                            .gap_1()
                            .items_end()
                            .p_2()
                            .rounded(px(6.))
                            .bg(cx.theme().background)
                            .children(bars),
                    )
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
                        .text_base()
                        .font_semibold()
                        .child(t("额度变化历史趋势")),
                )
                .children(rows),
        )
    }

    fn render_settings_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let client_id = self.store.read(cx).active_lamplighter_client_id();
        let client_manifest = swivox_core::plugin_registry::installed_plugin_manifest(&client_id);
        let client_display_name = client_manifest
            .as_ref()
            .map(|m| m.name.clone())
            .unwrap_or_else(|| client_id.clone());
        let is_antigravity = client_id == "antigravity";
        let is_gemini = client_id == "gemini";
        let is_codex = client_id == "codex";
        let supports_ignition = match client_manifest
            .as_ref()
            .and_then(|m| m.features.lamplighter.as_ref())
        {
            Some(ll) => ll.supports_ignition,
            None => !is_gemini,
        };
        let enabled = self.draft_cfg.enabled;
        let ig_enabled = self.draft_cfg.ignition_for_client(&client_id).enabled;
        let prov_ig = self.draft_cfg.provider_rule(&client_id).ignite;
        let cc_gemini_ig = self
            .draft_cfg
            .is_cloudcode_group_ignite_enabled("antigravity", "Gemini");
        let cc_claude_gpt_ig = self
            .draft_cfg
            .is_cloudcode_group_ignite_enabled("antigravity", "Claude / GPT");
        let reset_sig = self.draft_cfg.codex_reset_updates.enabled;
        let mcp_en = self.draft_cfg.mcp_enabled;
        let mcp_key = self.draft_cfg.mcp_key.clone();
        let preset_now = self.draft_cfg.webhook.preset.clone();
        let cid_for_sw = client_id.clone();

        let group_switches_section: AnyElement = if is_antigravity {
            div()
                .v_flex()
                .w_full()
                .gap_2()
                .child(
                    div()
                        .h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .p_3()
                        .rounded(px(8.))
                        .bg(cx.theme().secondary.opacity(0.24))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_medium()
                                        .child(format!("Antigravity · {}", t("Gemini 额度组自动点火"))),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(t("5 小时窗口重置后从当前账号可用模型中动态选择轻量模型触发新一轮计时")),
                                ),
                        )
                        .child(
                            Switch::new("ll-prov-ig-ag-gemini")
                                .checked(cc_gemini_ig)
                                .on_click(cx.listener(move |v, checked: &bool, _, cx| {
                                    v.draft_cfg
                                        .set_antigravity_group_ignite("Gemini", *checked);
                                    let cfg = v.collect_config_from_inputs(cx);
                                    v.store
                                        .update(cx, |s, cx| s.save_lamplighter_config(cfg, cx));
                                })),
                        ),
                )
                .child(
                    div()
                        .h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_4()
                        .p_3()
                        .rounded(px(8.))
                        .bg(cx.theme().secondary.opacity(0.24))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_medium()
                                        .child(format!(
                                            "Antigravity · {}",
                                            t("Claude / GPT 额度组自动点火")
                                        )),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(t("5 小时窗口重置后从当前账号可用的 Claude / GPT 模型中动态选择触发新一轮计时")),
                                ),
                        )
                        .child(
                            Switch::new("ll-prov-ig-ag-claude-gpt")
                                .checked(cc_claude_gpt_ig)
                                .on_click(cx.listener(move |v, checked: &bool, _, cx| {
                                    v.draft_cfg.set_antigravity_group_ignite(
                                        "Claude / GPT",
                                        *checked,
                                    );
                                    let cfg = v.collect_config_from_inputs(cx);
                                    v.store
                                        .update(cx, |s, cx| s.save_lamplighter_config(cfg, cx));
                                })),
                        ),
                )
                .into_any_element()
        } else if is_gemini {
            div()
                .h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_4()
                .p_3()
                .rounded(px(8.))
                .bg(cx.theme().secondary.opacity(0.24))
                .border_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .child(t("Gemini.app 独立 5h / 7d 额度实时监控")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(t("直接轮询 Google Gemini 原生额度接口，与 Antigravity Cloud Code 额度完全物理独立")),
                        ),
                )
                .child(AppBadge::good(t("独立额度池")))
                .into_any_element()
        } else if is_codex {
            div()
                .h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_4()
                .p_3()
                .rounded(px(8.))
                .bg(cx.theme().secondary.opacity(0.24))
                .border_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .child(t("GPT / Codex 自动点火")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(t("5 小时窗口重置后自动拉取当前账号可用模型列表并动态选择轻量模型触发计时")),
                        ),
                )
                .child(
                    Switch::new("ll-prov-ig-codex")
                        .checked(prov_ig)
                        .on_click(cx.listener(|v, checked: &bool, _, cx| {
                            v.draft_cfg
                                .providers
                                .entry("codex".to_string())
                                .or_default()
                                .ignite = *checked;
                            let cfg = v.collect_config_from_inputs(cx);
                            v.store
                                .update(cx, |s, cx| s.save_lamplighter_config(cfg, cx));
                        })),
                )
                .into_any_element()
        } else if supports_ignition {
            let cid_prov = client_id.clone();
            div()
                .h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_4()
                .p_3()
                .rounded(px(8.))
                .bg(cx.theme().secondary.opacity(0.24))
                .border_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .child(tf("{0} 5h 窗口自动点火", &[&client_display_name])),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(t("由该独立服务商插件通过 lamplighter.ignite RPC 执行最小流式点火")),
                        ),
                )
                .child(
                    Switch::new(SharedString::from(format!("ll-prov-ig-{client_id}")))
                        .checked(prov_ig)
                        .on_click(cx.listener(move |v, checked: &bool, _, cx| {
                            v.draft_cfg
                                .providers
                                .entry(cid_prov.clone())
                                .or_default()
                                .ignite = *checked;
                            let cfg = v.collect_config_from_inputs(cx);
                            v.store
                                .update(cx, |s, cx| s.save_lamplighter_config(cfg, cx));
                        })),
                )
                .into_any_element()
        } else {
            div()
                .h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_4()
                .p_3()
                .rounded(px(8.))
                .bg(cx.theme().secondary.opacity(0.24))
                .border_1()
                .border_color(cx.theme().border)
                .child(
                    div()
                        .v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_xs()
                                .font_medium()
                                .child(tf("{0} 独立额度实时监控", &[&client_display_name])),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(t("该插件仅开启只读额度监控与低余量告警推送，不执行后台自动点火")),
                        ),
                )
                .child(AppBadge::good(t("独立额度池")))
                .into_any_element()
        };

        div()
            .v_flex()
            .w_full()
            .gap_4()
            // 1. 监控总开关与自动点火日程
            .child(panel_card(
                cx,
                div()
                    .v_flex()
                    .w_full()
                    .gap_3p5()
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .child(
                                div()
                                    .v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_base()
                                            .font_semibold()
                                            .child(t("后台监控与 5 小时窗口自动点火")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(t("在每个 5 小时额度窗口重置后 3 秒自动发送极小 OK 请求（首包 2 秒即断流），让下一周期无缝开始计时")),
                                    ),
                            )
                            .child(
                                Switch::new("ll-cfg-enabled")
                                    .checked(enabled)
                                    .on_click(cx.listener(|v, checked: &bool, _, cx| {
                                        v.draft_cfg.enabled = *checked;
                                        let cfg = v.collect_config_from_inputs(cx);
                                        v.store.update(cx, |s, cx| s.save_lamplighter_config(cfg, cx));
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .gap_3()
                            .items_center()
                            .flex_wrap()
                            .when(supports_ignition, |row| {
                                row.child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(t("自动点火开关：")),
                                        )
                                        .child(
                                            Switch::new("ll-cfg-ig-en")
                                                .checked(ig_enabled)
                                                .on_click(cx.listener(
                                                    move |v, checked: &bool, _, cx| {
                                                        v.draft_cfg
                                                            .ignition_for_client_mut(&cid_for_sw)
                                                            .enabled = *checked;
                                                        let cfg = v.collect_config_from_inputs(cx);
                                                        v.store.update(cx, |s, cx| {
                                                            s.save_lamplighter_config(cfg, cx)
                                                        });
                                                    },
                                                )),
                                        ),
                                )
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(t("开始小时：")),
                                        )
                                        .child(
                                            div().w(px(72.)).child(Input::new(&self.start_hour_input)),
                                        ),
                                )
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(t("结束小时：")),
                                        )
                                        .child(
                                            div().w(px(72.)).child(Input::new(&self.end_hour_input)),
                                        ),
                                )
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .gap_1p5()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(t("宽限(分)：")),
                                        )
                                        .child(
                                            div().w(px(72.)).child(Input::new(&self.end_grace_input)),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(t("轮询间隔(秒)：")),
                                    )
                                    .child(div().w(px(88.)).child(Input::new(&self.poll_secs_input))),
                            ),
                    )
                    .child(group_switches_section),
            ))
            // 2. Bark 与通用 Webhook 推送 + 三档提醒阈值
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
                                    .text_base()
                                    .font_semibold()
                                    .child(t("Bark 与通用 Webhook 提醒推送")),
                            )
                            .child(
                                AppButton::new("ll-test-push")
                                    .outline()
                                    .small()
                                    .icon(IconName::Send)
                                    .label(t("发送测试推送"))
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        let cfg = v.collect_config_from_inputs(cx);
                                        v.store.update(cx, |s, cx| s.test_lamplighter_push(cfg, cx));
                                    })),
                            ),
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
                                    .child(t("Bark 推送地址（留空不启用 Bark）")),
                            )
                            .child(Input::new(&self.bark_url_input))
                            .child(
                                div()
                                    .h_flex()
                                    .flex_wrap()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_medium()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(t("通用 Webhook 模板与地址（飞书 / 钉钉 / Telegram / ntfy）")),
                                    )
                                    .child(
                                        div().h_flex().flex_wrap().gap_1p5().children(
                                            [
                                                ("feishu", t("飞书")),
                                                ("dingtalk", t("钉钉")),
                                                ("telegram", "Telegram".to_string()),
                                                ("ntfy", "ntfy".to_string()),
                                            ]
                                            .into_iter()
                                            .map(|(p, lbl)| {
                                                let active = preset_now == p;
                                                let b = AppButton::new(SharedString::from(
                                                    format!("ll-wh-preset-{p}"),
                                                ))
                                                .small()
                                                .label(lbl);
                                                let b = if active {
                                                    b.selected(true)
                                                } else {
                                                    b.outline()
                                                };
                                                b.on_click(cx.listener(move |v, _, _, cx| {
                                                    v.draft_cfg.webhook.preset = p.to_string();
                                                    let cfg = v.collect_config_from_inputs(cx);
                                                    v.store.update(cx, |s, cx| {
                                                        s.save_lamplighter_config(cfg, cx)
                                                    });
                                                }))
                                            }),
                                        ),
                                    ),
                            )
                            .child(Input::new(&self.webhook_url_input)),
                    )
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .flex_wrap()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(t("三档提醒阈值(%)：")),
                                    )
                                    .child(div().w(px(72.)).child(Input::new(&self.notice_th_input)))
                                    .child(div().w(px(72.)).child(Input::new(&self.low_th_input)))
                                    .child(div().w(px(72.)).child(Input::new(&self.crit_th_input))),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(t("转发 Did Codex Reset 排期信号")),
                                    )
                                    .child(
                                        Switch::new("ll-did-codex-reset")
                                            .checked(reset_sig)
                                            .on_click(cx.listener(|v, checked: &bool, _, cx| {
                                                v.draft_cfg.codex_reset_updates.enabled = *checked;
                                                let cfg = v.collect_config_from_inputs(cx);
                                                v.store.update(cx, |s, cx| {
                                                    s.save_lamplighter_config(cfg, cx)
                                                });
                                            })),
                                    ),
                            ),
                    ),
            ))
            // 3. 本地 Streamable HTTP /mcp 服务与保存栏
            .child(panel_card(
                cx,
                div()
                    .v_flex()
                    .w_full()
                    .gap_3p5()
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .child(
                                div()
                                    .v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_base()
                                            .font_semibold()
                                            .child(t("本地 Streamable HTTP MCP 脱敏配额接口")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(t("供编码 Agent 查询实时脱敏配额与近期重置事件（常量时间 SHA-256 Bearer 鉴权）")),
                                    ),
                            )
                            .child(
                                Switch::new("ll-mcp-en")
                                    .checked(mcp_en)
                                    .on_click(cx.listener(|v, checked: &bool, _, cx| {
                                        v.draft_cfg.mcp_enabled = *checked;
                                        if *checked && v.draft_cfg.mcp_key.trim().is_empty() {
                                            v.draft_cfg.mcp_key = generate_mcp_bearer_key();
                                        }
                                        let cfg = v.collect_config_from_inputs(cx);
                                        v.store.update(cx, |s, cx| s.save_lamplighter_config(cfg, cx));
                                    })),
                            ),
                    )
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
                                    .flex_1()
                                    .min_w(px(220.))
                                    .child(div().w(px(210.)).child(Input::new(&self.mcp_listen_input)))
                                    .when(!mcp_key.is_empty(), |r| {
                                        let key_cp = mcp_key.clone();
                                        r.child(
                                            AppButton::new("ll-copy-mcp-key")
                                                .outline()
                                                .small()
                                                .icon(IconName::Copy)
                                                .label(t("复制 MCP 密钥"))
                                                .on_click(move |_, _, cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(key_cp.clone()),
                                                    );
                                                }),
                                        )
                                    })
                                    .child(
                                        AppButton::new("ll-regen-mcp-key")
                                            .outline()
                                            .small()
                                            .icon(IconName::RefreshCw)
                                            .label(t("重置密钥"))
                                            .on_click(cx.listener(|v, _, _, cx| {
                                                v.draft_cfg.mcp_key = generate_mcp_bearer_key();
                                                let cfg = v.collect_config_from_inputs(cx);
                                                v.store.update(cx, |s, cx| {
                                                    s.save_lamplighter_config(cfg, cx)
                                                });
                                            })),
                                    ),
                            )
                            .child(
                                AppButton::new("ll-save-all-cfg")
                                    .primary()
                                    .small()
                                    .icon(IconName::Save)
                                    .label(t("保存全部设置"))
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        let cfg = v.collect_config_from_inputs(cx);
                                        v.store.update(cx, |s, cx| s.save_lamplighter_config(cfg, cx));
                                    })),
                            ),
                    )
                    .when(mcp_en && !mcp_key.is_empty(), |card| {
                        let listen_disp = self.draft_cfg.mcp_listen.trim().to_string();
                        card.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!(
                                    "Endpoint: POST http://{listen_disp}/mcp · Authorization: Bearer {}…",
                                    mcp_key.chars().take(12).collect::<String>()
                                )),
                        )
                    }),
            ))
    }
}

impl Render for LamplighterView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (snap, client_id, enabled_tools, tab, hours, win_filter, hide_emails, loading, cfg_version) = {
            let s = self.store.read(cx);
            (
                s.lamplighter_snapshot.clone(),
                s.active_lamplighter_client_id(),
                s.tool_entries
                    .iter()
                    .map(|t| {
                        let ll_cid = swivox_core::plugin_registry::installed_plugin_manifest(&t.id)
                            .and_then(|m| m.features.lamplighter)
                            .map(|l| l.client_id)
                            .filter(|cid| !cid.trim().is_empty())
                            .unwrap_or_else(|| t.id.clone());
                        (ll_cid, t.name.clone())
                    })
                    .collect::<Vec<_>>(),
                s.lamplighter_tab,
                s.lamplighter_history_hours,
                s.lamplighter_window_filter.clone(),
                s.lamplighter_hide_emails,
                s.lamplighter_loading,
                s.lamplighter_config_version,
            )
        };

        if enabled_tools.is_empty() {
            let st_goto_pc = self.store.clone();
            return div()
                .v_flex()
                .w_full()
                .gap_4()
                .child(panel_card(
                    cx,
                    div()
                        .v_flex()
                        .w_full()
                        .py_10()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .text_base()
                                .font_semibold()
                                .child(t("当前尚未开启任何服务商插件")),
                        )
                        .child(
                            div()
                                .max_w(px(560.))
                                .text_center()
                                .text_xs()
                                .line_height(px(19.))
                                .text_color(cx.theme().muted_foreground)
                                .child(t("前往「插件中心」按需安装或开启 Codex、Antigravity 或 Gemini 服务商插件后，对应客户端的工作区、后台守护与点灯人额度监控将自动挂载。")),
                        )
                        .child(
                            AppButton::new("ll-empty-goto-plugins")
                                .primary()
                                .small()
                                .icon(IconName::LayoutGrid)
                                .label(t("前往插件中心"))
                                .on_click(move |_, _, cx| {
                                    st_goto_pc
                                        .update(cx, |s, cx| s.navigate(Route::PluginCenter, cx));
                                }),
                        ),
                ));
        }

        if (!self.hydrated || self.last_config_version != cfg_version)
            && let Some(ref sp) = snap
        {
            self.hydrate_inputs(sp.config.clone(), &client_id, window, cx);
            self.last_client_id = client_id.clone();
            self.last_config_version = cfg_version;
        }

        if self.last_client_id != client_id {
            let prev_cid = self.last_client_id.clone();
            if !prev_cid.is_empty() {
                let prev_cig = self.draft_cfg.ignition_for_client_mut(&prev_cid);
                if let Ok(v) = self.start_hour_input.read(cx).value().trim().parse::<u8>() {
                    prev_cig.start_hour = v;
                }
                if let Ok(v) = self.end_hour_input.read(cx).value().trim().parse::<u8>() {
                    prev_cig.end_hour = v;
                }
                if let Ok(v) = self.end_grace_input.read(cx).value().trim().parse::<u16>() {
                    prev_cig.end_grace_minutes = v;
                }
            }
            self.last_client_id = client_id.clone();
            if let Some(ref sp) = snap {
                for (k, v) in &sp.config.client_ignition {
                    self.draft_cfg
                        .client_ignition
                        .entry(k.clone())
                        .or_insert_with(|| v.clone());
                }
            }
            let cig = self.draft_cfg.ignition_for_client(&client_id).clone();
            self.start_hour_input.update(cx, |inp, cx| {
                inp.set_value(cig.start_hour.to_string(), window, cx);
            });
            self.end_hour_input.update(cx, |inp, cx| {
                inp.set_value(cig.end_hour.to_string(), window, cx);
            });
            self.end_grace_input.update(cx, |inp, cx| {
                inp.set_value(cig.end_grace_minutes.to_string(), window, cx);
            });
        }

        let active_client_name = enabled_tools
            .iter()
            .find(|(tid, _)| *tid == client_id)
            .map(|(_, tname)| tname.clone())
            .unwrap_or_else(|| client_id.clone());
        let client_scope_badge = match client_id.as_str() {
            "antigravity" => t("隔离域：Antigravity 客户端"),
            "gemini" => t("隔离域：Gemini 客户端"),
            "codex" => t("隔离域：Codex 客户端"),
            _ => tf("隔离域：{0} 客户端", &[&active_client_name]),
        };
        let eff_client_proxy = snap
            .as_ref()
            .and_then(|s| s.client_effective_proxies.get(&client_id).cloned())
            .unwrap_or_else(|| "system (direct)".to_string());
        let client_switcher_pills: Vec<AnyElement> = if enabled_tools.len() > 1 {
            enabled_tools
                .iter()
                .map(|(tid, tname)| {
                    let active = *tid == client_id;
                    let next_id = tid.clone();
                    let st = self.store.clone();
                    AppButton::new(SharedString::from(format!("ll-client-sw-{tid}")))
                        .small()
                        .label(tname.clone())
                        .map(|b| if active { b.selected(true) } else { b.outline() })
                        .on_click(move |_, _, cx| {
                            let cid = next_id.clone();
                            st.update(cx, |s, cx| {
                                s.set_lamplighter_client_override(cid, cx)
                            });
                        })
                        .into_any_element()
                })
                .collect()
        } else {
            Vec::new()
        };

        let groups = snap.as_ref().map(|s| s.groups.clone()).unwrap_or_default();
        let events = snap.as_ref().map(|s| s.events.clone()).unwrap_or_default();
        let series = snap
            .as_ref()
            .map(|s| s.history_series.clone())
            .unwrap_or_default();
        let next_poll = snap.as_ref().map(|s| s.next_poll_at).unwrap_or(0);

        let st_tab = self.store.clone();
        let st_eye = self.store.clone();
        let st_ref = self.store.clone();

        div()
            .v_flex()
            .w_full()
            .gap_4()
            // 顶部页签与客户端隔离代理状态条
            .child(panel_card(
                cx,
                div()
                    .v_flex()
                    .w_full()
                    .gap_3()
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .flex_wrap()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .children(
                                        [
                                            ("overview", t("额度与自动点火")),
                                            ("history", t("趋势曲线与事件")),
                                            ("settings", t("推送与规则设置")),
                                        ]
                                        .into_iter()
                                        .map(|(id, lbl)| {
                                            let active = tab == id;
                                            let st = st_tab.clone();
                                            let b = AppButton::new(SharedString::from(format!(
                                                "ll-tab-{id}"
                                            )))
                                            .small()
                                            .label(lbl);
                                            let b =
                                                if active { b.selected(true) } else { b.outline() };
                                            b.on_click(move |_, _, cx| {
                                                st.update(cx, |s, cx| {
                                                    s.lamplighter_tab = id;
                                                    cx.notify();
                                                });
                                            })
                                        }),
                                    ),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        AppButton::new("ll-toggle-privacy")
                                            .outline()
                                            .small()
                                            .icon(if hide_emails {
                                                IconName::EyeOff
                                            } else {
                                                IconName::Eye
                                            })
                                            .label(if hide_emails {
                                                t("显示邮箱")
                                            } else {
                                                t("隐藏邮箱")
                                            })
                                            .on_click(move |_, _, cx| {
                                                st_eye.update(cx, |s, cx| {
                                                    s.lamplighter_hide_emails =
                                                        !s.lamplighter_hide_emails;
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                    .child(
                                        AppButton::new("ll-refresh-now")
                                            .primary()
                                            .small()
                                            .disabled(loading)
                                            .icon(IconName::RefreshCw)
                                            .label(if loading {
                                                t("刷新中...")
                                            } else {
                                                t("刷新当前客户端")
                                            })
                                            .on_click(move |_, _, cx| {
                                                st_ref.update(cx, |s, cx| {
                                                    s.refresh_lamplighter_remote(cx)
                                                });
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .pt_2p5()
                            .border_t_1()
                            .border_color(cx.theme().border)
                            .flex_wrap()
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .flex_wrap()
                                    .children(client_switcher_pills)
                                    .child(AppBadge::good(client_scope_badge))
                                    .child(AppBadge::info(format!(
                                        "{}: {eff_client_proxy}",
                                        t("客户端点火代理")
                                    ))),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(tf(
                                        "已监控 {0} 个额度组 · 下次轮询 {1}",
                                        &[
                                            &groups.len().to_string(),
                                            &Self::format_clock(Some(next_poll)),
                                        ],
                                    )),
                            ),
                    ),
            ))
            // 主体区域
            .child(match tab {
                "history" => {
                    let st_hr = self.store.clone();
                    let st_wf = self.store.clone();
                    // 动态汇总当前客户端实际存在的窗口 ID（保留 5h/7d 优先次序，并兼容 Codex Free 的 window-720h 等自定义窗口）
                    let mut filter_options: Vec<String> = vec!["all".to_string()];
                    let mut present_windows: Vec<String> = Vec::new();
                    for ser in &series {
                        if !present_windows.contains(&ser.window_id) {
                            present_windows.push(ser.window_id.clone());
                        }
                    }
                    if present_windows.is_empty() {
                        filter_options.push("five-hour".to_string());
                        filter_options.push("seven-day".to_string());
                    } else {
                        for standard in ["five-hour", "seven-day"] {
                            if present_windows.iter().any(|w| w == standard) {
                                filter_options.push(standard.to_string());
                            }
                        }
                        for extra in &present_windows {
                            if !filter_options.contains(extra) {
                                filter_options.push(extra.clone());
                            }
                        }
                    }
                    let effective_filter: String = if win_filter == "all"
                        || present_windows.is_empty()
                        || present_windows.iter().any(|w| w == &win_filter)
                    {
                        if filter_options.contains(&win_filter) {
                            win_filter.clone()
                        } else {
                            "all".to_string()
                        }
                    } else {
                        "all".to_string()
                    };

                    div()
                        .v_flex()
                        .w_full()
                        .gap_4()
                        .child(
                            div()
                                .h_flex()
                                .flex_wrap()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div().h_flex().flex_wrap().gap_2().children(
                                        filter_options.into_iter().map(|wf| {
                                            let active = effective_filter == wf;
                                            let st = st_wf.clone();
                                            let lbl = Self::history_window_filter_label(&wf);
                                            let next_wf = wf.clone();
                                            let b = AppButton::new(SharedString::from(format!(
                                                "ll-wf-{wf}"
                                            )))
                                            .small()
                                            .label(lbl);
                                            let b = if active {
                                                b.selected(true)
                                            } else {
                                                b.outline()
                                            };
                                            b.on_click(move |_, _, cx| {
                                                let target = next_wf.clone();
                                                st.update(cx, |s, cx| {
                                                    s.lamplighter_window_filter = target;
                                                    cx.notify();
                                                });
                                            })
                                        }),
                                    ),
                                )
                                .child(
                                    div().h_flex().gap_2().children(
                                        [
                                            (12u64, "12H"),
                                            (24u64, "24H"),
                                            (168u64, "7D"),
                                            (720u64, "30D"),
                                        ]
                                        .into_iter()
                                        .map(|(h, lbl)| {
                                            let active = hours == h;
                                            let st = st_hr.clone();
                                            let b = AppButton::new(SharedString::from(format!(
                                                "ll-hrs-{h}"
                                            )))
                                            .small()
                                            .label(lbl);
                                            let b = if active {
                                                b.selected(true)
                                            } else {
                                                b.outline()
                                            };
                                            b.on_click(move |_, _, cx| {
                                                st.update(cx, |s, cx| {
                                                    s.set_lamplighter_history_hours(h, cx);
                                                });
                                            })
                                        }),
                                    ),
                                ),
                        )
                        .child(Self::render_history_chart(cx, &series, &effective_filter))
                        .child(panel_card(
                            cx,
                            div()
                                .v_flex()
                                .w_full()
                                .gap_3()
                                .child(
                                    div()
                                        .text_base()
                                        .font_semibold()
                                        .child(t("最近点火与告警事件记录")),
                                )
                                .child(if events.is_empty() {
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(t("暂无历史事件记录。"))
                                        .into_any_element()
                                } else {
                                    let ev_rows: Vec<AnyElement> = events
                                        .iter()
                                        .take(25)
                                        .map(|ev| {
                                            div()
                                                .h_flex()
                                                .w_full()
                                                .items_center()
                                                .justify_between()
                                                .gap_3()
                                                .p_2p5()
                                                .rounded(px(8.))
                                                .bg(cx.theme().secondary.opacity(0.24))
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(cx.theme().foreground)
                                                        .child(ev.message.clone()),
                                                )
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child(Self::format_clock(Some(
                                                            ev.timestamp,
                                                        ))),
                                                )
                                                .into_any_element()
                                        })
                                        .collect();
                                    div().v_flex().w_full().gap_2().children(ev_rows).into_any_element()
                                }),
                        ))
                        .into_any_element()
                }
                "settings" => self.render_settings_tab(cx).into_any_element(),
                _ => {
                    let empty_hint = match client_id.as_str() {
                        "antigravity" => t("当前 Antigravity 客户端下暂无可监控账号。请先在「账号与配额」中添加或扫描导入 Antigravity 账号；各客户端账号与点火数据已物理隔离，互不混排。"),
                        "gemini" => t("当前 Gemini 客户端下暂无可监控账号。请先在「账号与配额」中完成原生 OAuth 登录（旧导入账号请点击「重新授权」升级）；各客户端额度与监控数据已物理隔离。"),
                        "codex" => t("当前 Codex 客户端下暂无可监控账号。请先在「官方账号」中添加或导入 Codex 账号；各客户端账号与点火数据已物理隔离，互不混排。"),
                        _ => tf("当前 {0} 客户端下暂无可监控账号。请先在该插件工作区的「账号与配额」页面添加或导入账号；各插件监控域已物理隔离。", &[&active_client_name]),
                    };

                    div()
                        .v_flex()
                        .w_full()
                        .gap_4()
                        .child(if groups.is_empty() {
                            panel_card(
                                cx,
                                div()
                                    .v_flex()
                                    .w_full()
                                    .py_8()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_medium()
                                            .child(t("当前客户端下尚未发现可监控账号")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(empty_hint),
                                    ),
                            )
                            .into_any_element()
                        } else {
                            let cards: Vec<AnyElement> = groups
                                .iter()
                                .map(|g| {
                                    self.render_group_card(g, hide_emails, cx)
                                        .into_any_element()
                                })
                                .collect();
                            div().v_flex().w_full().gap_3().children(cards).into_any_element()
                        })
                        .into_any_element()
                }
            })
    }
}
