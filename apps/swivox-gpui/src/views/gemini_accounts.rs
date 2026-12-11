//! `/Applications/Gemini.app` 多 Google 账号管理、OAuth PKCE 登录、二次确认重新授权、弹窗编辑、多选文件导出与 5h/7d 配额视图。

use chrono::{Local, TimeZone};
use gpui_kit::assets::IconName;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use swivox_backend::commands;
use swivox_backend::i18n::{t, tf};
use swivox_core::antigravity::AntigravityGroupQuota;
use swivox_plugin_gemini::accounts::GeminiAccount;

use crate::store::{AppStore, PendingActionConfirm};
use crate::views::{avatar_badge, modal_content_overlay, modal_dialog_overlay, panel_card};
use crate::widgets::{AppBadge, AppButton};

pub struct GeminiAccountsView {
    store: Entity<AppStore>,
    search_input: Entity<InputState>,
    manual_callback_input: Entity<InputState>,
    import_textarea: Entity<TextareaState>,
    edit_label_input: Entity<InputState>,
    edit_proxy_input: Entity<InputState>,
}

impl GeminiAccountsView {
    pub fn new(store: Entity<AppStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("搜索邮箱、备注或订阅等级"))
        });
        let manual_callback_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("http://localhost:xxxxx/auth/callback?code=...")
        });
        let import_textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t("粘贴导出的 JSON 数组，或每行一条 Google OAuth refresh_token"))
        });
        let edit_label_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("例如：Gemini 主力 Pro")));
        let edit_proxy_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("http://127.0.0.1:7890"));

        let st_search = store.clone();
        cx.subscribe(&search_input, move |_, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let q = input.read(cx).value().to_string();
                st_search.update(cx, |s, cx| {
                    s.gemini_search_query = q;
                    cx.notify();
                });
            }
        })
        .detach();

        cx.observe(&store, |_, _, cx| cx.notify()).detach();

        Self {
            store,
            search_input,
            manual_callback_input,
            import_textarea,
            edit_label_input,
            edit_proxy_input,
        }
    }

    fn format_reset_time(epoch: Option<i64>) -> String {
        let Some(ts) = epoch.filter(|v| *v > 0) else {
            return "-".to_string();
        };
        let now = chrono::Utc::now().timestamp();
        let diff = ts - now;
        let clock = Local
            .timestamp_opt(ts, 0)
            .single()
            .map(|dt| dt.format("%m/%d %H:%M").to_string())
            .unwrap_or_else(|| "-".to_string());
        if diff <= 0 {
            t("可重置")
        } else if diff >= 86_400 {
            format!("{}d · {clock}", (diff + 43_200) / 86_400)
        } else if diff >= 3600 {
            format!("{}h · {clock}", (diff + 1800) / 3600)
        } else {
            format!("{}m · {clock}", ((diff + 30) / 60).max(1))
        }
    }

    fn render_quota_bar(cx: &App, label: String, pct: f64, reset: Option<i64>) -> Div {
        let clamped = pct.clamp(0.0, 100.0);
        let fill_color = if clamped <= 15.0 {
            cx.theme().danger
        } else if clamped <= 45.0 {
            cx.theme().warning
        } else {
            cx.theme().success
        };

        div()
            .v_flex()
            .flex_1()
            .min_w(px(170.))
            .gap_1()
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .child(
                        div()
                            .font_medium()
                            .text_color(cx.theme().foreground)
                            .child(format!("{label} {:.0}%", clamped)),
                    )
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(Self::format_reset_time(reset)),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(px(6.))
                    .rounded_full()
                    .overflow_hidden()
                    .bg(cx.theme().secondary)
                    .child(
                        div()
                            .h_full()
                            .rounded_full()
                            .w(relative((clamped / 100.0) as f32))
                            .bg(fill_color),
                    ),
            )
    }

    fn render_group_quotas(cx: &App, groups: &[AntigravityGroupQuota]) -> Div {
        if groups.is_empty() {
            return div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(t("暂无配额缓存，点击「刷新配额」拉取实时 5h / 7d 额度。"));
        }
        let rows: Vec<AnyElement> = groups
            .iter()
            .map(|g| {
                let mut row = div().h_flex().flex_wrap().w_full().items_center().gap_3();
                row = row.child(
                    div()
                        .w(px(110.))
                        .text_xs()
                        .font_semibold()
                        .text_color(cx.theme().muted_foreground)
                        .child(g.display_name.clone()),
                );
                if let Some(p5) = g.five_hour_percentage {
                    row = row.child(Self::render_quota_bar(
                        cx,
                        "5h".to_string(),
                        p5,
                        g.five_hour_reset_time,
                    ));
                }
                if let Some(p7) = g.weekly_percentage {
                    row = row.child(Self::render_quota_bar(
                        cx,
                        "7d".to_string(),
                        p7,
                        g.weekly_reset_time,
                    ));
                }
                row.into_any_element()
            })
            .collect();
        div().v_flex().w_full().gap_2().children(rows)
    }

    fn render_account_card(
        &self,
        cx: &App,
        acc: &GeminiAccount,
        active_id: Option<&str>,
    ) -> AnyElement {
        let is_active = active_id == Some(acc.id.as_str());
        let data = self.store.read(cx);
        let switching = data.gemini_switching_id.as_deref() == Some(acc.id.as_str());
        let refreshing = data.gemini_refreshing_id.as_deref() == Some(acc.id.as_str());

        let tier = acc
            .quota
            .as_ref()
            .map(|q| q.subscription_tier.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "FREE".to_string());
        let tier_badge = if tier.eq_ignore_ascii_case("ultra") {
            AppBadge::good("ULTRA")
        } else if tier.eq_ignore_ascii_case("pro") {
            AppBadge::info("PRO")
        } else {
            AppBadge::secondary(tier)
        };

        let proxy_badge = match acc.proxy_mode.as_str() {
            "direct" => AppBadge::outline(t("强制直连")),
            "custom" => AppBadge::info(
                acc.egress_proxy_url
                    .clone()
                    .unwrap_or_else(|| "custom".to_string()),
            ),
            _ => AppBadge::secondary(t("跟随启动代理")),
        };

        let initial = acc
            .email
            .chars()
            .next()
            .unwrap_or('G')
            .to_ascii_uppercase()
            .to_string();

        let acc_switch = acc.clone();
        let id_refresh = acc.id.clone();
        let id_reauth = acc.id.clone();
        let email_reauth = acc.email.clone();
        let ckey_reauth = acc.token.oauth_client_key.clone();
        let acc_edit = acc.clone();
        let id_del = acc.id.clone();

        let st_switch = self.store.clone();
        let st_refresh = self.store.clone();
        let st_reauth = self.store.clone();
        let st_del = self.store.clone();
        let lbl_inp = self.edit_label_input.clone();
        let px_inp = self.edit_proxy_input.clone();
        let st_edit = self.store.clone();

        let groups = acc
            .quota
            .as_ref()
            .map(|q| q.groups.as_slice())
            .unwrap_or(&[]);

        div()
            .v_flex()
            .w_full()
            .gap_3()
            .p_4()
            .rounded(px(12.))
            .bg(cx.theme().background)
            .border_1()
            .border_color(if is_active {
                cx.theme().primary.opacity(0.55)
            } else {
                cx.theme().border
            })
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
                            .items_center()
                            .gap_3()
                            .flex_1()
                            .min_w(px(220.))
                            .child(avatar_badge(cx, initial))
                            .child(
                                div()
                                    .v_flex()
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
                                                    .text_sm()
                                                    .font_semibold()
                                                    .child(acc.email.clone()),
                                            )
                                            .child(tier_badge)
                                            .when_some(acc.label.clone(), |r, lbl| {
                                                r.child(AppBadge::outline(lbl))
                                            })
                                            .when(is_active, |r| {
                                                r.child(AppBadge::good(t("当前生效")))
                                            })
                                            .when(acc.disabled, |r| {
                                                r.child(AppBadge::warn(t("已停用")))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .h_flex()
                                            .flex_wrap()
                                            .items_center()
                                            .gap_2()
                                            .child(proxy_badge)
                                            .when_some(acc.token.project_id.clone(), |r, pid| {
                                                r.child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child(format!("Project: {pid}")),
                                                )
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .child(
                                AppButton::new(SharedString::from(format!(
                                    "gem-acc-use-{}",
                                    acc.id
                                )))
                                .primary()
                                .small()
                                .disabled(switching)
                                .icon(IconName::Rocket)
                                .label(if switching {
                                    t("切换中…")
                                } else if is_active {
                                    t("重新应用")
                                } else {
                                    t("切换账号")
                                })
                                .on_click(move |_, _, cx| {
                                    let target = acc_switch.clone();
                                    st_switch.update(cx, |s, cx| {
                                        s.gemini_use_confirm_account = Some(target);
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                AppButton::new(SharedString::from(format!(
                                    "gem-acc-ref-{}",
                                    acc.id
                                )))
                                .outline()
                                .small()
                                .disabled(refreshing)
                                .icon(IconName::RefreshCw)
                                .label(t("刷新配额"))
                                .on_click(move |_, _, cx| {
                                    let id = id_refresh.clone();
                                    st_refresh.update(cx, |s, cx| {
                                        s.refresh_single_gemini_quota(id, cx)
                                    });
                                }),
                            )
                            .child(
                                AppButton::new(SharedString::from(format!(
                                    "gem-acc-reauth-{}",
                                    acc.id
                                )))
                                .outline()
                                .small()
                                .icon(IconName::KeyRound)
                                .label(t("重新授权"))
                                .on_click(move |_, _, cx| {
                                    let id = id_reauth.clone();
                                    let em = email_reauth.clone();
                                    let ck = ckey_reauth.clone();
                                    st_reauth.update(cx, |s, cx| {
                                        s.request_action_confirm(
                                            PendingActionConfirm::ReauthGeminiAccount {
                                                account_id: id,
                                                email: em,
                                                client_key: ck,
                                            },
                                            cx,
                                        );
                                    });
                                }),
                            )
                            .child(
                                AppButton::new(SharedString::from(format!(
                                    "gem-acc-edit-{}",
                                    acc.id
                                )))
                                .outline()
                                .small()
                                .label(t("编辑"))
                                .on_click(move |_, window, cx| {
                                    let target = acc_edit.clone();
                                    lbl_inp.update(cx, |st, cx| {
                                        st.set_value(
                                            target.label.clone().unwrap_or_default(),
                                            window,
                                            cx,
                                        );
                                    });
                                    px_inp.update(cx, |st, cx| {
                                        st.set_value(
                                            target.egress_proxy_url.clone().unwrap_or_default(),
                                            window,
                                            cx,
                                        );
                                    });
                                    st_edit.update(cx, |s, cx| {
                                        s.gemini_edit_proxy_mode = target.proxy_mode.clone();
                                        s.gemini_edit_disabled = target.disabled;
                                        s.gemini_editing_id = Some(target.id.clone());
                                        cx.notify();
                                    });
                                }),
                            )
                            .child(
                                AppButton::new(SharedString::from(format!(
                                    "gem-acc-del-{}",
                                    acc.id
                                )))
                                .outline()
                                .small_icon()
                                .icon(IconName::Trash)
                                .on_click(move |_, _, cx| {
                                    let id = id_del.clone();
                                    st_del.update(cx, |s, cx| {
                                        s.gemini_delete_confirm_id = Some(id);
                                        cx.notify();
                                    });
                                }),
                            ),
                    ),
            )
            .child(Self::render_group_quotas(cx, groups))
            .into_any_element()
    }

    fn render_overlays(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let data = self.store.read(cx);

        // 1. 切换账号确认弹窗
        if let Some(target) = data.gemini_use_confirm_account.clone() {
            let email = target.email.clone();
            let id_sync_only = target.id.clone();
            let id_restart = target.id.clone();
            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_only = self.store.clone();
            let st_restart = self.store.clone();

            return Some(modal_dialog_overlay(
                cx,
                "modal-use-gemini-account",
                t("切换 Gemini 账号"),
                tf(
                    "将把「{0}」的 Google OAuth 凭据写入 ~/.gemini/（Code Mode / Helpers/agy 即时生效）。注意：Gemini.app 主对话窗口的网页 SSO 会话由 Apple Team ID 钥匙串独立隔离管理；若选择重启，将同时按该账号专属免 TUN 代理重新拉起 Gemini.app。",
                    &[&email],
                ),
                false,
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| {
                        s.gemini_use_confirm_account = None;
                        cx.notify();
                    });
                },
                vec![
                    AppButton::new("gem-use-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.gemini_use_confirm_account = None;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    AppButton::new("gem-use-sync-only")
                        .secondary()
                        .small()
                        .label(t("仅同步 Code Mode (~/.gemini)"))
                        .on_click(move |_, _, cx| {
                            let id = id_sync_only.clone();
                            st_only.update(cx, |s, cx| {
                                s.switch_gemini_account_with_mode(id, false, cx)
                            });
                        })
                        .into_any_element(),
                    AppButton::new("gem-use-restart")
                        .primary()
                        .small()
                        .icon(IconName::Rocket)
                        .label(t("切换并重启 Gemini"))
                        .on_click(move |_, _, cx| {
                            let id = id_restart.clone();
                            st_restart.update(cx, |s, cx| {
                                s.switch_gemini_account_with_mode(id, true, cx)
                            });
                        })
                        .into_any_element(),
                ],
            ));
        }

        // 2. 删除账号确认弹窗
        if let Some(del_id) = data.gemini_delete_confirm_id.clone() {
            let email = data
                .gemini_snapshot
                .as_ref()
                .and_then(|s| s.state.accounts.iter().find(|a| a.id == del_id))
                .map(|a| a.email.clone())
                .unwrap_or_else(|| del_id.clone());
            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_exec = self.store.clone();

            return Some(modal_dialog_overlay(
                cx,
                "modal-delete-gemini-account",
                t("删除 Gemini 账号"),
                tf("确定从本地 Gemini 插件账号池中移除「{0}」吗？", &[&email]),
                true,
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| {
                        s.gemini_delete_confirm_id = None;
                        cx.notify();
                    });
                },
                vec![
                    AppButton::new("gem-del-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.gemini_delete_confirm_id = None;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    AppButton::new("gem-del-exec")
                        .danger()
                        .small()
                        .icon(IconName::Trash)
                        .label(t("确认删除"))
                        .on_click(move |_, _, cx| {
                            let id = del_id.clone();
                            st_exec.update(cx, |s, cx| s.delete_gemini_account(id, cx));
                        })
                        .into_any_element(),
                ],
            ));
        }

        // 3. 账号编辑弹窗（备注 + 账号级隔离代理 + 停用开关）
        if let Some(edit_id) = data.gemini_editing_id.clone() {
            let email = data
                .gemini_snapshot
                .as_ref()
                .and_then(|s| s.state.accounts.iter().find(|a| a.id == edit_id))
                .map(|a| a.email.clone())
                .unwrap_or_default();
            let cur_mode = data.gemini_edit_proxy_mode.clone();
            let cur_disabled = data.gemini_edit_disabled;
            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_sw = self.store.clone();
            let ent_save = cx.entity();

            let mode_btns: Vec<AnyElement> = [
                ("inherit", t("跟随启动代理")),
                ("direct", t("强制直连")),
                ("custom", t("自定义专属代理")),
            ]
            .into_iter()
            .map(|(m, lbl)| {
                let active = cur_mode == m;
                let st = self.store.clone();
                AppButton::new(SharedString::from(format!("gem-ed-pm-{m}")))
                    .small()
                    .label(lbl)
                    .map(|b| if active { b.selected(true) } else { b.outline() })
                    .on_click(move |_, _, cx| {
                        st.update(cx, |s, cx| {
                            s.gemini_edit_proxy_mode = m.to_string();
                            cx.notify();
                        });
                    })
                    .into_any_element()
            })
            .collect();

            let content = div()
                .v_flex()
                .w_full()
                .gap_3()
                .child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(t("账号备注标签")),
                        )
                        .child(Input::new(&self.edit_label_input)),
                )
                .child(
                    div()
                        .v_flex()
                        .gap_1p5()
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(t("账号专属网络代理模式")),
                        )
                        .child(div().h_flex().flex_wrap().gap_1p5().children(mode_btns)),
                )
                .when(cur_mode == "custom", |col| {
                    col.child(Input::new(&self.edit_proxy_input))
                })
                .child(
                    div()
                        .h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .p_2p5()
                        .rounded(px(8.))
                        .bg(cx.theme().secondary.opacity(0.24))
                        .child(
                            div()
                                .text_xs()
                                .child(t("暂停此账号参与点灯人配额轮询与自动点火")),
                        )
                        .child(
                            Switch::new("gem-ed-disabled-sw")
                                .checked(cur_disabled)
                                .on_change(move |val, _, cx| {
                                    let v = *val;
                                    st_sw.update(cx, |s, cx| {
                                        s.gemini_edit_disabled = v;
                                        cx.notify();
                                    });
                                }),
                        ),
                )
                .into_any_element();

            return Some(modal_content_overlay(
                cx,
                "modal-edit-gemini-account",
                t("编辑 Gemini 账号"),
                Some(SharedString::from(email)),
                px(540.),
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| {
                        s.gemini_editing_id = None;
                        cx.notify();
                    });
                },
                content,
                vec![
                    AppButton::new("gem-ed-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.gemini_editing_id = None;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    AppButton::new("gem-ed-save")
                        .primary()
                        .small()
                        .icon(IconName::Check)
                        .label(t("保存"))
                        .on_click(move |_, _, cx| {
                            let id = edit_id.clone();
                            ent_save.update(cx, |v, cx| {
                                let lbl = v.edit_label_input.read(cx).value().to_string();
                                let url = v.edit_proxy_input.read(cx).value().to_string();
                                v.store.update(cx, |s, cx| {
                                    let pm = s.gemini_edit_proxy_mode.clone();
                                    let dis = s.gemini_edit_disabled;
                                    s.save_gemini_account_meta(id, lbl, pm, url, dis, cx);
                                });
                            });
                        })
                        .into_any_element(),
                ],
            ));
        }

        // 4. 多选导出弹窗（支持全选 / 清空、复制剪贴板或保存 0600 JSON 文件）
        if data.gemini_export_modal_open {
            let accounts = data
                .gemini_snapshot
                .as_ref()
                .map(|s| s.state.accounts.clone())
                .unwrap_or_default();
            let selected_set = data.gemini_export_selected_ids.clone();
            let saving = data.gemini_export_saving;
            let total_count = accounts.len();
            let selected_count = accounts
                .iter()
                .filter(|a| selected_set.contains(&a.id))
                .count();
            let all_ids: Vec<String> = accounts.iter().map(|a| a.id.clone()).collect();

            let rows: Vec<AnyElement> = accounts
                .into_iter()
                .map(|acc| {
                    let checked = selected_set.contains(&acc.id);
                    let id_chk = acc.id.clone();
                    let st_chk = self.store.clone();
                    div()
                        .h_flex()
                        .w_full()
                        .items_center()
                        .gap_2p5()
                        .p_2p5()
                        .rounded(px(8.))
                        .bg(cx.theme().secondary.opacity(if checked { 0.4 } else { 0.2 }))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            Checkbox::new(SharedString::from(format!("gem-exp-chk-{}", acc.id)))
                                .checked(checked)
                                .on_change(move |_, _, cx| {
                                    let id = id_chk.clone();
                                    st_chk.update(cx, |s, cx| {
                                        if !s.gemini_export_selected_ids.remove(&id) {
                                            s.gemini_export_selected_ids.insert(id);
                                        }
                                        cx.notify();
                                    });
                                }),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_medium()
                                .child(acc.email),
                        )
                        .when_some(acc.label, |r, lbl| r.child(AppBadge::outline(lbl)))
                        .into_any_element()
                })
                .collect();

            let st_all = self.store.clone();
            let st_none = self.store.clone();
            let st_dismiss = self.store.clone();
            let st_cancel = self.store.clone();
            let st_copy = self.store.clone();
            let st_file = self.store.clone();

            let content = div()
                .v_flex()
                .w_full()
                .gap_3()
                .child(
                    div()
                        .h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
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
                                    AppButton::new("gem-exp-all")
                                        .outline()
                                        .small()
                                        .label(t("全选"))
                                        .on_click(move |_, _, cx| {
                                            let ids = all_ids.clone();
                                            st_all.update(cx, |s, cx| {
                                                s.gemini_export_selected_ids =
                                                    ids.into_iter().collect();
                                                cx.notify();
                                            });
                                        }),
                                )
                                .child(
                                    AppButton::new("gem-exp-none")
                                        .outline()
                                        .small()
                                        .label(t("清空"))
                                        .on_click(move |_, _, cx| {
                                            st_none.update(cx, |s, cx| {
                                                s.gemini_export_selected_ids.clear();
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
                        .max_h(px(300.))
                        .overflow_y_scrollbar()
                        .gap_2()
                        .children(rows),
                )
                .into_any_element();

            return Some(modal_content_overlay(
                cx,
                "modal-export-gemini-accounts",
                t("导出 Gemini 账号"),
                Some(SharedString::from(t(
                    "勾选需要导出的账号，可保存为本地 JSON 文件或复制到剪贴板。导出文件包含敏感令牌，请妥善保管。",
                ))),
                px(600.),
                move |_, cx| {
                    st_dismiss.update(cx, |s, cx| {
                        s.gemini_export_modal_open = false;
                        cx.notify();
                    });
                },
                content,
                vec![
                    AppButton::new("gem-exp-cancel")
                        .outline()
                        .small()
                        .label(t("取消"))
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.gemini_export_modal_open = false;
                                cx.notify();
                            });
                        })
                        .into_any_element(),
                    AppButton::new("gem-exp-copy")
                        .secondary()
                        .small()
                        .disabled(selected_count == 0 || saving)
                        .icon(IconName::Copy)
                        .label(t("复制 JSON"))
                        .on_click(move |_, _, cx| {
                            st_copy.update(cx, |s, cx| s.copy_selected_gemini_accounts(cx));
                        })
                        .into_any_element(),
                    AppButton::new("gem-exp-file")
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
                                s.export_selected_gemini_accounts_to_file(cx)
                            });
                        })
                        .into_any_element(),
                ],
            ));
        }

        None
    }
}

impl Render for GeminiAccountsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (snap, loading, waiting, oauth_session, reauth_target, import_open, query) = {
            let s = self.store.read(cx);
            (
                s.gemini_snapshot.clone(),
                s.gemini_loading,
                s.gemini_oauth_waiting,
                s.gemini_oauth_session.clone(),
                s.gemini_oauth_reauth_target.clone(),
                s.gemini_import_open,
                s.gemini_search_query.trim().to_ascii_lowercase(),
            )
        };

        let active_id = snap
            .as_ref()
            .and_then(|s| s.state.active_account_id.clone());
        let filtered: Vec<GeminiAccount> = snap
            .as_ref()
            .map(|s| s.state.accounts.clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|a| {
                if query.is_empty() {
                    return true;
                }
                a.email.to_ascii_lowercase().contains(&query)
                    || a.label
                        .as_deref()
                        .is_some_and(|l| l.to_ascii_lowercase().contains(&query))
                    || a.quota
                        .as_ref()
                        .is_some_and(|q| q.subscription_tier.to_ascii_lowercase().contains(&query))
            })
            .collect();

        let st_oauth = self.store.clone();
        let st_imp_local = self.store.clone();
        let st_sync_ag = self.store.clone();
        let st_imp_open = self.store.clone();
        let st_exp = self.store.clone();
        let st_ref_all = self.store.clone();

        let cards: AnyElement = if filtered.is_empty() {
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
                            .font_semibold()
                            .child(t("暂无已保存的 Gemini 账号")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(t("可点击上方「OAuth 浏览器登录」、「从 ~/.gemini 导入」或「从 Antigravity 同步账号」一键添加。")),
                    ),
            )
            .into_any_element()
        } else {
            let items: Vec<AnyElement> = filtered
                .iter()
                .map(|acc| self.render_account_card(cx, acc, active_id.as_deref()))
                .collect();
            div().v_flex().w_full().gap_3().children(items).into_any_element()
        };

        let overlays = self.render_overlays(cx);

        div()
            .v_flex()
            .w_full()
            .gap_4()
            .child(panel_card(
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
                            .child(div().w(px(260.)).child(Input::new(&self.search_input)))
                            .child(
                                div()
                                    .h_flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        AppButton::new("gem-acc-oauth")
                                            .primary()
                                            .small()
                                            .disabled(waiting)
                                            .icon(IconName::KeyRound)
                                            .label(t("OAuth 浏览器登录"))
                                            .on_click(move |_, _, cx| {
                                                st_oauth.update(cx, |s, cx| {
                                                    s.start_gemini_oauth("personal", cx)
                                                });
                                            }),
                                    )
                                    .child(
                                        AppButton::new("gem-acc-imp-dot")
                                            .outline()
                                            .small()
                                            .disabled(loading)
                                            .icon(IconName::FolderOpen)
                                            .label(t("从 ~/.gemini 导入"))
                                            .on_click(move |_, _, cx| {
                                                st_imp_local.update(cx, |s, cx| {
                                                    s.import_local_dot_gemini_account(cx)
                                                });
                                            }),
                                    )
                                    .child(
                                        AppButton::new("gem-acc-sync-ag")
                                            .outline()
                                            .small()
                                            .icon(IconName::RefreshCw)
                                            .label(t("从 Antigravity 同步账号"))
                                            .on_click(move |_, _, cx| {
                                                st_sync_ag.update(cx, |s, cx| {
                                                    s.sync_gemini_accounts_from_antigravity(cx)
                                                });
                                            }),
                                    )
                                    .child(
                                        AppButton::new("gem-acc-open-imp")
                                            .outline()
                                            .small()
                                            .label(t("导入 JSON / Token"))
                                            .on_click(move |_, _, cx| {
                                                st_imp_open.update(cx, |s, cx| {
                                                    s.gemini_import_open = !s.gemini_import_open;
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                    .child(
                                        AppButton::new("gem-acc-open-exp")
                                            .outline()
                                            .small()
                                            .icon(IconName::Download)
                                            .label(t("导出"))
                                            .on_click(move |_, _, cx| {
                                                st_exp.update(cx, |s, cx| {
                                                    s.open_gemini_export_modal(cx)
                                                });
                                            }),
                                    )
                                    .child(
                                        AppButton::new("gem-acc-ref-all")
                                            .outline()
                                            .small()
                                            .disabled(loading)
                                            .icon(IconName::RefreshCw)
                                            .label(t("刷新全部配额"))
                                            .on_click(move |_, _, cx| {
                                                st_ref_all.update(cx, |s, cx| {
                                                    s.refresh_all_gemini_quotas(cx)
                                                });
                                            }),
                                    ),
                            ),
                    )
                    .when_some(oauth_session, |col, sess| {
                        let url_copy = sess.verification_uri.clone();
                        let url_open = sess.verification_uri.clone();
                        let st_cancel = self.store.clone();
                        let ent_verify = cx.entity();
                        let header_lbl = match reauth_target {
                            Some((_, email)) => tf("正在重新授权：{0}", &[&email]),
                            None => t("等待浏览器完成 Google OAuth 授权…"),
                        };
                        col.child(
                            div()
                                .v_flex()
                                .w_full()
                                .gap_2p5()
                                .p_3p5()
                                .rounded(px(10.))
                                .bg(cx.theme().primary.opacity(0.08))
                                .border_1()
                                .border_color(cx.theme().primary.opacity(0.35))
                                .child(
                                    div()
                                        .h_flex()
                                        .flex_wrap()
                                        .w_full()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div().text_xs().font_semibold().child(header_lbl),
                                        )
                                        .child(
                                            div()
                                                .h_flex()
                                                .items_center()
                                                .gap_1p5()
                                                .child(
                                                    AppButton::new("gem-oauth-copy-url")
                                                        .outline()
                                                        .small()
                                                        .icon(IconName::Copy)
                                                        .label(t("复制授权链接"))
                                                        .on_click(move |_, _, cx| {
                                                            cx.write_to_clipboard(
                                                                ClipboardItem::new_string(
                                                                    url_copy.clone(),
                                                                ),
                                                            );
                                                        }),
                                                )
                                                .child(
                                                    AppButton::new("gem-oauth-open-url")
                                                        .outline()
                                                        .small()
                                                        .label(t("打开浏览器"))
                                                        .on_click(move |_, _, _| {
                                                            let _ = commands::open_external_url(
                                                                url_open.clone(),
                                                            );
                                                        }),
                                                )
                                                .child(
                                                    AppButton::new("gem-oauth-cancel")
                                                        .outline()
                                                        .small()
                                                        .label(t("取消"))
                                                        .on_click(move |_, _, cx| {
                                                            st_cancel.update(cx, |s, cx| {
                                                                s.cancel_gemini_oauth(cx)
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
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .child(Input::new(&self.manual_callback_input)),
                                        )
                                        .child(
                                            AppButton::new("gem-oauth-manual-sub")
                                                .primary()
                                                .small()
                                                .label(t("验证回调"))
                                                .on_click(move |_, _, cx| {
                                                    ent_verify.update(cx, |v, cx| {
                                                        let raw = v
                                                            .manual_callback_input
                                                            .read(cx)
                                                            .value()
                                                            .to_string();
                                                        v.store.update(cx, |s, cx| {
                                                            s.submit_gemini_manual_callback(
                                                                raw, cx,
                                                            );
                                                        });
                                                    });
                                                }),
                                        ),
                                ),
                        )
                    })
                    .when(import_open, |col| {
                        let ent_imp = cx.entity();
                        let st_cls = self.store.clone();
                        col.child(
                            div()
                                .v_flex()
                                .w_full()
                                .gap_2()
                                .p_3p5()
                                .rounded(px(10.))
                                .bg(cx.theme().secondary.opacity(0.24))
                                .border_1()
                                .border_color(cx.theme().border)
                                .child(div().h(px(120.)).child(Textarea::new(&self.import_textarea)))
                                .child(
                                    div()
                                        .h_flex()
                                        .justify_end()
                                        .gap_2()
                                        .child(
                                            AppButton::new("gem-imp-cancel")
                                                .outline()
                                                .small()
                                                .label(t("取消"))
                                                .on_click(move |_, _, cx| {
                                                    st_cls.update(cx, |s, cx| {
                                                        s.gemini_import_open = false;
                                                        cx.notify();
                                                    });
                                                }),
                                        )
                                        .child(
                                            AppButton::new("gem-imp-exec")
                                                .primary()
                                                .small()
                                                .disabled(loading)
                                                .label(t("确认导入"))
                                                .on_click(move |_, _, cx| {
                                                    ent_imp.update(cx, |v, cx| {
                                                        let raw = v
                                                            .import_textarea
                                                            .read(cx)
                                                            .value()
                                                            .to_string();
                                                        v.store.update(cx, |s, cx| {
                                                            s.import_gemini_tokens_text(raw, cx);
                                                        });
                                                    });
                                                }),
                                        ),
                                ),
                        )
                    }),
            ))
            .child(cards)
            .when_some(overlays, |root, ov| root.child(ov))
    }
}
