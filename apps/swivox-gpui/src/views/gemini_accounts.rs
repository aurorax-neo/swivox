//! 通用标准服务商插件（`uiMode == "standard"`：Antigravity / Gemini / 第三方插件）
//! 多账号 OAuth PKCE 登录、二次确认重新授权、本机扫描导入、多分组 5h/7d 配额、多模式切号、弹窗编辑与多选导出视图。

use chrono::{Local, TimeZone};
use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable as _, StyledExt as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use swivox_backend::commands;
use swivox_backend::i18n::{Language, t, tf};
use swivox_core::plugin_registry::installed_plugin_manifest;
use swivox_plugin_api::{
    PluginAccountsFeatureSpec, PluginOAuthClientSpec, PluginSwitchModeSpec, StandardAccountItem,
    StandardQuotaGroupBar,
};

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
                .placeholder("http://localhost:xxxxx/oauth-callback?code=...")
        });
        let import_textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t("粘贴导出的 JSON 数组，或每行一条 OAuth refresh_token"))
        });
        let edit_label_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("例如：主力 Pro 账号")));
        let edit_proxy_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("http://127.0.0.1:7890"));

        let st_search = store.clone();
        cx.subscribe(&search_input, move |_, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let q = input.read(cx).value().to_string();
                st_search.update(cx, |s, cx| {
                    s.std_accounts_search_query = q;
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

    fn render_quota_groups(
        cx: &App,
        acc: &StandardAccountItem,
        groups: &[StandardQuotaGroupBar],
        lang: Language,
    ) -> Div {
        if acc.needs_reauth {
            let warn = if lang == Language::En {
                acc.reauth_warning_en
                    .clone()
                    .or_else(|| acc.reauth_warning_zh.clone())
            } else {
                acc.reauth_warning_zh.clone()
            }
            .unwrap_or_else(|| t("当前账号凭据需要点击右上角「重新授权」完成升级。"));
            return div()
                .h_flex()
                .w_full()
                .items_center()
                .p_2p5()
                .rounded(px(8.))
                .bg(cx.theme().warning.opacity(0.12))
                .border_1()
                .border_color(cx.theme().warning.opacity(0.38))
                .text_xs()
                .text_color(cx.theme().warning)
                .child(warn);
        }

        let mut col = div().v_flex().w_full().gap_2();
        if let Some(ref qerr) = acc.quota_error {
            col = col.child(
                div()
                    .p_2()
                    .rounded(px(6.))
                    .bg(cx.theme().danger.opacity(0.12))
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(qerr.clone()),
            );
        }

        for grp in groups {
            if grp.windows.is_empty() {
                let hint = if lang == Language::En {
                    grp.empty_hint_en
                        .clone()
                        .or_else(|| grp.empty_hint_zh.clone())
                } else {
                    grp.empty_hint_zh.clone()
                }
                .unwrap_or_else(|| t("暂无缓存额度，点击「刷新」查询最新窗口配额。"));
                let mut row = div().h_flex().flex_wrap().w_full().items_center().gap_2();
                row = row.child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(hint),
                );
                for b in &grp.extra_badges {
                    row = row.child(AppBadge::info(b.clone()));
                }
                col = col.child(row);
                continue;
            }

            let mut row = div().h_flex().flex_wrap().w_full().items_center().gap_3();
            row = row.child(
                div()
                    .w(px(120.))
                    .text_xs()
                    .font_semibold()
                    .truncate()
                    .text_color(cx.theme().muted_foreground)
                    .child(grp.display_name.clone()),
            );
            for w in &grp.windows {
                row = row.child(Self::render_quota_bar(
                    cx,
                    w.short_label.clone(),
                    w.remaining_percent,
                    w.reset_at,
                ));
            }
            for b in &grp.extra_badges {
                row = row.child(AppBadge::info(b.clone()));
            }
            col = col.child(row);
        }
        col
    }

    fn render_account_card(
        &self,
        cx: &App,
        entity: &Entity<Self>,
        acc: &StandardAccountItem,
        active_id: Option<&str>,
        switch_modes: &[PluginSwitchModeSpec],
        default_oauth_key: &str,
    ) -> AnyElement {
        let is_active = active_id == Some(acc.id.as_str());
        let data = self.store.read(cx);
        let lang = data.prefs.language;
        let switching = data.std_switching_id.as_deref() == Some(acc.id.as_str());
        let refreshing = data.std_refreshing_id.as_deref() == Some(acc.id.as_str());

        let tier_badge = match acc.tier_tone.as_str() {
            "good" => AppBadge::good(acc.tier_label.clone()),
            "info" => AppBadge::info(acc.tier_label.clone()),
            "warn" => AppBadge::warn(acc.tier_label.clone()),
            "bad" => AppBadge::bad(acc.tier_label.clone()),
            _ => AppBadge::secondary(acc.tier_label.clone()),
        };

        let initial = acc
            .email
            .chars()
            .next()
            .unwrap_or('A')
            .to_ascii_uppercase()
            .to_string();

        let id_refresh = acc.id.clone();
        let id_reauth = acc.id.clone();
        let email_reauth = acc.email.clone();
        let ckey_reauth = if acc.oauth_client_key.trim().is_empty() {
            default_oauth_key.to_string()
        } else {
            acc.oauth_client_key.clone()
        };
        let acc_edit = acc.clone();
        let id_del = acc.id.clone();

        let st_refresh = self.store.clone();
        let st_reauth = self.store.clone();
        let st_del = self.store.clone();
        let ent_edit = entity.clone();

        let switch_btns: Vec<AnyElement> = switch_modes
            .iter()
            .map(|m| {
                let lbl = if lang == Language::En && !m.label_en.is_empty() {
                    m.label_en.clone()
                } else {
                    m.label_zh.clone()
                };
                let aid = acc.id.clone();
                let mode_key = m.key.clone();
                let st_sw = self.store.clone();
                let mut btn = AppButton::new(SharedString::from(format!(
                    "std-acc-sw-{}-{}",
                    acc.id, m.key
                )))
                .small()
                .disabled(switching || acc.needs_reauth)
                .label(if switching && m.primary {
                    t("切换中…")
                } else {
                    lbl
                });
                btn = if m.primary {
                    if is_active {
                        btn.secondary().icon(IconName::RefreshCw)
                    } else {
                        btn.primary().icon(IconName::Check)
                    }
                } else {
                    btn.outline()
                };
                btn.on_click(move |_, _, cx| {
                    let id = aid.clone();
                    let mk = mode_key.clone();
                    st_sw.update(cx, |s, cx| s.switch_standard_plugin_account(id, mk, cx));
                })
                .into_any_element()
            })
            .collect();

        let extra_pills: Vec<AnyElement> = acc
            .extra_meta
            .iter()
            .map(|m| AppBadge::outline(m.clone()).into_any_element())
            .collect();

        let border_col = if is_active {
            cx.theme().primary.opacity(0.60)
        } else {
            cx.theme().border
        };

        div()
            .v_flex()
            .w_full()
            .gap_3()
            .p_4()
            .rounded(px(12.))
            .bg(cx.theme().secondary.opacity(if is_active { 0.36 } else { 0.24 }))
            .border_1()
            .border_color(border_col)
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
                                    .gap_1()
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
                                            .when_some(acc.label.clone(), |r, lbl| {
                                                r.child(AppBadge::info(lbl))
                                            })
                                            .child(tier_badge)
                                            .when(is_active, |r| {
                                                r.child(AppBadge::good(t("当前生效")))
                                            })
                                            .when(acc.disabled, |r| {
                                                r.child(AppBadge::warn(t("已停用监控")))
                                            }),
                                    )
                                    .when(!extra_pills.is_empty(), |col| {
                                        col.child(
                                            div()
                                                .h_flex()
                                                .flex_wrap()
                                                .items_center()
                                                .gap_1p5()
                                                .children(extra_pills),
                                        )
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .when(!acc.needs_reauth, |bar| {
                                bar.children(switch_btns)
                                    .child(
                                        div()
                                            .w(px(1.))
                                            .h(px(16.))
                                            .mx_0p5()
                                            .bg(cx.theme().border),
                                    )
                                    .child(
                                        AppButton::new(SharedString::from(format!(
                                            "std-acc-refresh-{}",
                                            acc.id
                                        )))
                                        .ghost()
                                        .small_icon()
                                        .disabled(refreshing)
                                        .icon(IconName::RefreshCw)
                                        .tooltip(if refreshing {
                                            t("刷新中…")
                                        } else {
                                            t("刷新配额")
                                        })
                                        .on_click(move |_, _, cx| {
                                            let id = id_refresh.clone();
                                            st_refresh.update(cx, |s, cx| {
                                                s.refresh_single_standard_plugin_quota(id, cx)
                                            });
                                        }),
                                    )
                            })
                            .child({
                                let reauth_btn = AppButton::new(SharedString::from(format!(
                                    "std-acc-reauth-{}",
                                    acc.id
                                )))
                                .icon(IconName::KeyRound);
                                let reauth_btn = if acc.needs_reauth {
                                    reauth_btn.primary().small().label(t("重新授权"))
                                } else {
                                    reauth_btn.ghost().small_icon().tooltip(t("重新授权"))
                                };
                                reauth_btn.on_click(move |_, _, cx| {
                                    let id = id_reauth.clone();
                                    let em = email_reauth.clone();
                                    let ck = ckey_reauth.clone();
                                    st_reauth.update(cx, |s, cx| {
                                        s.request_action_confirm(
                                            PendingActionConfirm::ReauthStandardPluginAccount {
                                                account_id: id,
                                                email: em,
                                                client_key: ck,
                                            },
                                            cx,
                                        );
                                    });
                                })
                            })
                            .when(acc.needs_reauth, |bar| {
                                bar.child(
                                    div()
                                        .w(px(1.))
                                        .h(px(16.))
                                        .mx_0p5()
                                        .bg(cx.theme().border),
                                )
                            })
                            .child(
                                AppButton::new(SharedString::from(format!(
                                    "std-acc-edit-{}",
                                    acc.id
                                )))
                                .ghost()
                                .small_icon()
                                .icon(IconName::SquarePen)
                                .tooltip(t("编辑账号"))
                                .on_click(move |_, window, cx| {
                                    let target = acc_edit.clone();
                                    ent_edit.update(cx, |v, cx| {
                                        v.edit_label_input.update(cx, |inp, cx| {
                                            inp.set_value(
                                                target.label.clone().unwrap_or_default(),
                                                window,
                                                cx,
                                            );
                                        });
                                        v.edit_proxy_input.update(cx, |inp, cx| {
                                            inp.set_value(
                                                target.egress_proxy_url.clone().unwrap_or_default(),
                                                window,
                                                cx,
                                            );
                                        });
                                        v.store.update(cx, |s, cx| {
                                            s.std_editing_id = Some(target.id.clone());
                                            s.std_edit_proxy_mode = if target.proxy_mode.is_empty()
                                            {
                                                "inherit".to_string()
                                            } else {
                                                target.proxy_mode.clone()
                                            };
                                            s.std_edit_disabled = target.disabled;
                                            cx.notify();
                                        });
                                    });
                                }),
                            )
                            .child(
                                AppButton::new(SharedString::from(format!(
                                    "std-acc-del-{}",
                                    acc.id
                                )))
                                .ghost()
                                .small_icon()
                                .icon(IconName::Trash)
                                .tooltip(t("删除账号"))
                                .on_click(move |_, _, cx| {
                                    let id = id_del.clone();
                                    st_del.update(cx, |s, cx| {
                                        s.std_delete_confirm_id = Some(id);
                                        cx.notify();
                                    });
                                }),
                            ),
                    ),
            )
            .child(Self::render_quota_groups(
                cx,
                acc,
                &acc.quota_groups,
                lang,
            ))
            .into_any_element()
    }

    pub fn render_modal_overlay(&self, entity: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        self.render_delete_confirm_modal(cx)
            .or_else(|| self.render_oauth_modal(entity, cx))
            .or_else(|| self.render_import_modal(entity, cx))
            .or_else(|| self.render_edit_modal(entity, cx))
            .or_else(|| self.render_export_modal(cx))
    }

    fn render_oauth_modal(&self, entity: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        let (sess_opt, waiting) = {
            let s = self.store.read(cx);
            (s.std_oauth_session.clone(), s.std_oauth_waiting)
        };
        let sess = sess_opt?;
        let url_copy = sess.verification_uri.clone();
        let url_open = sess.verification_uri.clone();
        let st_cancel = self.store.clone();
        let st_dismiss = self.store.clone();
        let ent_submit = entity.clone();

        let body = div()
            .v_flex()
            .w_full()
            .gap_3()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t("浏览器已自动打开授权页。若本机回环回调被系统防火墙拦截，可将浏览器跳转后的完整 localhost 回调链接粘贴到下方手动完成验证：")),
            )
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(
                        AppButton::new("std-oauth-reopen")
                            .outline()
                            .small()
                            .icon(IconName::ExternalLink)
                            .label(t("重新打开授权页"))
                            .on_click(move |_, _, _| {
                                let _ = commands::open_external_url(url_open.clone());
                            }),
                    )
                    .child(
                        AppButton::new("std-oauth-copy-url")
                            .outline()
                            .small()
                            .icon(IconName::Copy)
                            .label(t("复制授权链接"))
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(url_copy.clone()));
                            }),
                    ),
            )
            .child(Input::new(&self.manual_callback_input))
            .into_any_element();

        Some(modal_content_overlay(
            cx,
            "modal-std-oauth-wait",
            t("正在等待 OAuth 浏览器授权…"),
            None,
            px(560.),
            move |_, cx| {
                st_dismiss.update(cx, |s, cx| s.cancel_standard_plugin_oauth(cx));
            },
            body,
            vec![
                AppButton::new("std-oauth-cancel")
                    .outline()
                    .small()
                    .label(t("取消登录"))
                    .on_click(move |_, _, cx| {
                        st_cancel.update(cx, |s, cx| s.cancel_standard_plugin_oauth(cx));
                    })
                    .into_any_element(),
                AppButton::new("std-oauth-manual-submit")
                    .primary()
                    .small()
                    .disabled(!waiting && sess.login_id.is_empty())
                    .icon(IconName::Check)
                    .label(t("验证回调链接"))
                    .on_click(move |_, window, cx| {
                        ent_submit.update(cx, |v, cx| {
                            let raw = v.manual_callback_input.read(cx).value().to_string();
                            v.manual_callback_input
                                .update(cx, |st, cx| st.set_value("", window, cx));
                            v.store.update(cx, |s, cx| {
                                s.submit_standard_plugin_manual_callback(raw, cx)
                            });
                        });
                    })
                    .into_any_element(),
            ],
        ))
    }

    fn render_import_modal(&self, entity: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        let (open, loading) = {
            let s = self.store.read(cx);
            (s.std_import_open, s.std_accounts_loading)
        };
        if !open {
            return None;
        }
        let st_dismiss = self.store.clone();
        let st_cancel = self.store.clone();
        let ent_exec = entity.clone();

        let content = div()
            .v_flex()
            .w_full()
            .h(px(210.))
            .child(Textarea::new(&self.import_textarea))
            .into_any_element();

        Some(modal_content_overlay(
            cx,
            "modal-std-acc-import",
            t("导入账号凭据"),
            Some(SharedString::from(t(
                "支持粘贴 Swivox 导出的账号 JSON 数组，或每行一条 OAuth refresh_token。",
            ))),
            px(580.),
            move |_, cx| {
                st_dismiss.update(cx, |s, cx| {
                    s.std_import_open = false;
                    cx.notify();
                });
            },
            content,
            vec![
                AppButton::new("std-imp-cancel")
                    .outline()
                    .small()
                    .label(t("取消"))
                    .on_click(move |_, _, cx| {
                        st_cancel.update(cx, |s, cx| {
                            s.std_import_open = false;
                            cx.notify();
                        });
                    })
                    .into_any_element(),
                AppButton::new("std-imp-exec")
                    .primary()
                    .small()
                    .disabled(loading)
                    .icon(IconName::Download)
                    .label(if loading {
                        t("导入中…")
                    } else {
                        t("确认导入")
                    })
                    .on_click(move |_, window, cx| {
                        ent_exec.update(cx, |v, cx| {
                            let raw = v.import_textarea.read(cx).value().to_string();
                            v.import_textarea
                                .update(cx, |st, cx| st.set_value("", window, cx));
                            v.store.update(cx, |s, cx| {
                                s.import_standard_plugin_tokens_text(raw, cx)
                            });
                        });
                    })
                    .into_any_element(),
            ],
        ))
    }

    fn render_edit_modal(&self, entity: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        let (edit_id, cur_mode, cur_disabled, nodes, accounts) = {
            let s = self.store.read(cx);
            let id = s.std_editing_id.clone()?;
            let accs = s
                .std_plugin_snapshot
                .as_ref()
                .map(|w| w.accounts.accounts.clone())
                .unwrap_or_default();
            (
                id,
                s.std_edit_proxy_mode.clone(),
                s.std_edit_disabled,
                s.network_proxy_snapshot.config.nodes.clone(),
                accs,
            )
        };
        let acc = accounts.into_iter().find(|a| a.id == edit_id)?;

        let st_dismiss = self.store.clone();
        let st_cancel = self.store.clone();
        let st_sw = self.store.clone();
        let ent_save = entity.clone();
        let id_save = edit_id.clone();

        let mut mode_opts = vec![
            ("inherit".to_string(), t("跟随插件代理")),
            ("direct".to_string(), t("强制直连")),
            ("custom".to_string(), t("自定义单号代理")),
        ];
        for n in &nodes {
            mode_opts.push((format!("node:{}", n.id), n.name.clone()));
        }
        let mode_btns: Vec<AnyElement> = mode_opts
            .into_iter()
            .map(|(mval, mlbl)| {
                let selected = cur_mode == mval;
                let st = self.store.clone();
                AppButton::new(SharedString::from(format!("std-ed-pm-{mval}")))
                    .small()
                    .label(mlbl)
                    .map(|b| if selected { b.selected(true) } else { b.outline() })
                    .on_click(move |_, _, cx| {
                        let next_m = mval.clone();
                        st.update(cx, |s, cx| {
                            s.std_edit_proxy_mode = next_m;
                            cx.notify();
                        });
                    })
                    .into_any_element()
            })
            .collect();

        let body = div()
            .v_flex()
            .w_full()
            .gap_3p5()
            .child(
                div()
                    .v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(div().text_xs().font_medium().child(t("备注名称")))
                    .child(Input::new(&self.edit_label_input)),
            )
            .child(
                div()
                    .v_flex()
                    .w_full()
                    .gap_1p5()
                    .child(div().text_xs().font_medium().child(t("单号专属代理策略")))
                    .child(div().h_flex().flex_wrap().gap_1p5().children(mode_btns))
                    .when(cur_mode == "custom", |col| {
                        col.child(Input::new(&self.edit_proxy_input))
                    }),
            )
            .child(
                div()
                    .h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .p_2p5()
                    .rounded(px(8.))
                    .bg(cx.theme().secondary.opacity(0.22))
                    .child(
                        div()
                            .text_xs()
                            .child(t("停用此账号的点灯人后台配额轮询与自动点火")),
                    )
                    .child(
                        Switch::new("std-ed-disabled-sw")
                            .checked(cur_disabled)
                            .on_change(move |val, _, cx| {
                                let v = *val;
                                st_sw.update(cx, |s, cx| {
                                    s.std_edit_disabled = v;
                                    cx.notify();
                                });
                            }),
                    ),
            )
            .into_any_element();

        Some(modal_content_overlay(
            cx,
            "modal-std-edit-account",
            tf("编辑账号：{0}", &[&acc.email]),
            None,
            px(560.),
            move |_, cx| {
                st_dismiss.update(cx, |s, cx| {
                    s.std_editing_id = None;
                    cx.notify();
                });
            },
            body,
            vec![
                AppButton::new("std-ed-cancel")
                    .outline()
                    .small()
                    .label(t("取消"))
                    .on_click(move |_, _, cx| {
                        st_cancel.update(cx, |s, cx| {
                            s.std_editing_id = None;
                            cx.notify();
                        });
                    })
                    .into_any_element(),
                AppButton::new("std-ed-save")
                    .primary()
                    .small()
                    .icon(IconName::Check)
                    .label(t("保存设置"))
                    .on_click(move |_, _, cx| {
                        let aid = id_save.clone();
                        ent_save.update(cx, |v, cx| {
                            let lbl = v.edit_label_input.read(cx).value().to_string();
                            let purl = v.edit_proxy_input.read(cx).value().to_string();
                            v.store.update(cx, |s, cx| {
                                let pm = s.std_edit_proxy_mode.clone();
                                let dis = s.std_edit_disabled;
                                s.save_standard_plugin_account_meta(aid, lbl, pm, purl, dis, cx);
                            });
                        });
                    })
                    .into_any_element(),
            ],
        ))
    }

    fn render_export_modal(&self, cx: &App) -> Option<AnyElement> {
        let data = self.store.read(cx);
        if !data.std_export_modal_open {
            return None;
        }
        let accounts = data
            .std_plugin_snapshot
            .as_ref()
            .map(|w| w.accounts.accounts.clone())
            .unwrap_or_default();
        let selected_ids = data.std_export_selected_ids.clone();
        let saving = data.std_export_saving;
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
            .into_iter()
            .map(|acc| {
                let checked = selected_ids.contains(&acc.id);
                let aid = acc.id.clone();
                let st_row = self.store.clone();
                div()
                    .id(SharedString::from(format!("std-exp-row-{}", acc.id)))
                    .h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .p_2p5()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .bg(cx.theme().secondary.opacity(if checked { 0.34 } else { 0.16 }))
                    .border_1()
                    .border_color(if checked {
                        cx.theme().primary.opacity(0.45)
                    } else {
                        cx.theme().border
                    })
                    .on_click(move |_, _, cx| {
                        let id = aid.clone();
                        st_row.update(cx, |s, cx| {
                            if !s.std_export_selected_ids.remove(&id) {
                                s.std_export_selected_ids.insert(id);
                            }
                            cx.notify();
                        });
                    })
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2p5()
                            .child({
                                let st_chk = self.store.clone();
                                let id_chk = acc.id.clone();
                                Checkbox::new(SharedString::from(format!(
                                    "std-exp-chk-{}",
                                    acc.id
                                )))
                                .checked(checked)
                                .on_change(move |_, _, cx| {
                                    let id = id_chk.clone();
                                    st_chk.update(cx, |s, cx| {
                                        if !s.std_export_selected_ids.remove(&id) {
                                            s.std_export_selected_ids.insert(id);
                                        }
                                        cx.notify();
                                    });
                                })
                            })
                            .child(div().text_xs().font_semibold().child(acc.email))
                            .when_some(acc.label, |r, l| r.child(AppBadge::info(l))),
                    )
                    .child(AppBadge::secondary(acc.tier_label))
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
                                AppButton::new("std-exp-sel-all")
                                    .outline()
                                    .small()
                                    .label(t("全选"))
                                    .on_click(move |_, _, cx| {
                                        let ids = all_ids.clone();
                                        st_sel_all.update(cx, |s, cx| {
                                            s.std_export_selected_ids = ids.into_iter().collect();
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                AppButton::new("std-exp-sel-inv")
                                    .outline()
                                    .small()
                                    .label(t("反选"))
                                    .on_click(move |_, _, cx| {
                                        let ids = all_ids_inv.clone();
                                        st_sel_inv.update(cx, |s, cx| {
                                            let next = ids
                                                .into_iter()
                                                .filter(|id| !s.std_export_selected_ids.contains(id))
                                                .collect();
                                            s.std_export_selected_ids = next;
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                AppButton::new("std-exp-sel-none")
                                    .outline()
                                    .small()
                                    .label(t("清空"))
                                    .on_click(move |_, _, cx| {
                                        st_sel_none.update(cx, |s, cx| {
                                            s.std_export_selected_ids.clear();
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

        Some(modal_content_overlay(
            cx,
            "modal-std-export-accounts",
            t("多选导出账号"),
            Some(SharedString::from(t(
                "勾选需要导出的账号，可保存为本地 0600 权限 JSON 文件或复制到剪贴板。导出数据含敏感令牌，请妥善保管。",
            ))),
            px(600.),
            move |_, cx| {
                st_dismiss.update(cx, |s, cx| {
                    s.std_export_modal_open = false;
                    cx.notify();
                });
            },
            content,
            vec![
                AppButton::new("std-exp-cancel")
                    .outline()
                    .small()
                    .label(t("取消"))
                    .on_click(move |_, _, cx| {
                        st_cancel.update(cx, |s, cx| {
                            s.std_export_modal_open = false;
                            cx.notify();
                        });
                    })
                    .into_any_element(),
                AppButton::new("std-exp-copy")
                    .secondary()
                    .small()
                    .disabled(selected_count == 0 || saving)
                    .icon(IconName::Copy)
                    .label(t("复制 JSON"))
                    .on_click(move |_, _, cx| {
                        st_copy.update(cx, |s, cx| s.copy_selected_standard_plugin_accounts(cx));
                    })
                    .into_any_element(),
                AppButton::new("std-exp-file")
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
                            s.export_selected_standard_plugin_accounts_to_file(cx)
                        });
                    })
                    .into_any_element(),
            ],
        ))
    }

    fn render_delete_confirm_modal(&self, cx: &App) -> Option<AnyElement> {
        let data = self.store.read(cx);
        let del_id = data.std_delete_confirm_id.clone()?;
        let email = data
            .std_plugin_snapshot
            .as_ref()
            .and_then(|w| w.accounts.accounts.iter().find(|a| a.id == del_id))
            .map(|a| a.email.clone())
            .unwrap_or_else(|| del_id.clone());

        let st_dismiss = self.store.clone();
        let st_cancel = self.store.clone();
        let st_exec = self.store.clone();

        Some(modal_dialog_overlay(
            cx,
            "modal-std-del-acc",
            t("删除账号？"),
            tf("确定从本地移除账号「{0}」吗？此操作不可撤销。", &[&email]),
            true,
            move |_, cx| {
                st_dismiss.update(cx, |s, cx| {
                    s.std_delete_confirm_id = None;
                    cx.notify();
                });
            },
            vec![
                AppButton::new("std-del-cancel")
                    .outline()
                    .small()
                    .label(t("取消"))
                    .on_click(move |_, _, cx| {
                        st_cancel.update(cx, |s, cx| {
                            s.std_delete_confirm_id = None;
                            cx.notify();
                        });
                    })
                    .into_any_element(),
                AppButton::new("std-del-ok")
                    .danger()
                    .small()
                    .icon(IconName::Trash)
                    .label(t("确认删除"))
                    .on_click(move |_, _, cx| {
                        let id = del_id.clone();
                        st_exec
                            .update(cx, |s, cx| s.delete_standard_plugin_account(id, cx));
                    })
                    .into_any_element(),
            ],
        ))
    }
}

impl Render for GeminiAccountsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (active_tool, ws_opt, query, loading, lang) = {
            let s = self.store.read(cx);
            (
                s.active_tool.clone(),
                s.std_plugin_snapshot
                    .clone()
                    .filter(|w| w.plugin_id == s.active_tool),
                s.std_accounts_search_query.clone(),
                s.std_accounts_loading,
                s.prefs.language,
            )
        };

        let manifest = installed_plugin_manifest(&active_tool);
        let acc_spec: PluginAccountsFeatureSpec = manifest
            .as_ref()
            .and_then(|m| m.features.accounts.clone())
            .unwrap_or_default();

        let oauth_clients: Vec<PluginOAuthClientSpec> = if acc_spec.oauth_clients.is_empty() {
            vec![PluginOAuthClientSpec {
                key: "default".to_string(),
                label_zh: "OAuth 登录".to_string(),
                label_en: "OAuth Sign-In".to_string(),
            }]
        } else {
            acc_spec.oauth_clients.clone()
        };
        let default_oauth_key = oauth_clients[0].key.clone();

        let switch_modes: Vec<PluginSwitchModeSpec> = if acc_spec.switch_modes.is_empty() {
            vec![PluginSwitchModeSpec {
                key: "default".to_string(),
                label_zh: "切换账号".to_string(),
                label_en: "Switch".to_string(),
                primary: true,
            }]
        } else {
            acc_spec.switch_modes.clone()
        };

        let active_id = ws_opt
            .as_ref()
            .and_then(|w| w.accounts.active_account_id.clone());
        let all_accounts = ws_opt
            .as_ref()
            .map(|w| w.accounts.accounts.clone())
            .unwrap_or_default();
        let q_lower = query.trim().to_ascii_lowercase();
        let filtered: Vec<_> = all_accounts
            .iter()
            .filter(|a| {
                q_lower.is_empty()
                    || a.email.to_ascii_lowercase().contains(&q_lower)
                    || a.tier_label.to_ascii_lowercase().contains(&q_lower)
                    || a.label
                        .as_deref()
                        .unwrap_or_default()
                        .to_ascii_lowercase()
                        .contains(&q_lower)
            })
            .collect();

        let oauth_btns: Vec<AnyElement> = if acc_spec.oauth {
            oauth_clients
                .iter()
                .enumerate()
                .map(|(idx, c)| {
                    let lbl = if lang == Language::En && !c.label_en.is_empty() {
                        c.label_en.clone()
                    } else {
                        c.label_zh.clone()
                    };
                    let ck = c.key.clone();
                    let st = self.store.clone();
                    let mut btn =
                        AppButton::new(SharedString::from(format!("std-acc-oauth-{}", c.key)))
                            .small()
                            .icon(IconName::Plus)
                            .label(lbl);
                    btn = if idx == 0 { btn.primary() } else { btn.outline() };
                    btn.on_click(move |_, _, cx| {
                        let key = ck.clone();
                        st.update(cx, |s, cx| s.start_standard_plugin_oauth(key, cx));
                    })
                    .into_any_element()
                })
                .collect()
        } else {
            Vec::new()
        };

        let local_scan_label = if lang == Language::En {
            acc_spec
                .local_scan_import_label_en
                .clone()
                .or(acc_spec.local_scan_import_label_zh.clone())
        } else {
            acc_spec.local_scan_import_label_zh.clone()
        };

        let st_local_scan = self.store.clone();
        let st_open_imp = self.store.clone();
        let st_open_exp = self.store.clone();
        let st_refresh_all = self.store.clone();

        let this_entity = cx.entity();
        let cards: Vec<AnyElement> = filtered
            .into_iter()
            .map(|acc| {
                self.render_account_card(
                    cx,
                    &this_entity,
                    acc,
                    active_id.as_deref(),
                    &switch_modes,
                    &default_oauth_key,
                )
            })
            .collect();

        let has_search_query = !query.is_empty();
        let st_clear_search = self.store.clone();
        let search_inp_clear = self.search_input.clone();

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
                        div()
                            .h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .children(oauth_btns)
                            .when_some(local_scan_label, |row, lbl| {
                                row.child(
                                    AppButton::new("std-acc-local-scan")
                                        .outline()
                                        .small()
                                        .disabled(loading)
                                        .icon(IconName::FolderOpen)
                                        .label(lbl)
                                        .on_click(move |_, _, cx| {
                                            st_local_scan.update(cx, |s, cx| {
                                                s.import_standard_plugin_local_accounts(cx)
                                            });
                                        }),
                                )
                            }),
                    )
                    .child(
                        div()
                            .h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .when(acc_spec.token_import, |row| {
                                row.child(
                                    AppButton::new("std-acc-open-import")
                                        .outline()
                                        .small()
                                        .icon(IconName::Download)
                                        .label(t("导入"))
                                        .on_click(move |_, _, cx| {
                                            st_open_imp.update(cx, |s, cx| {
                                                s.std_import_open = true;
                                                cx.notify();
                                            });
                                        }),
                                )
                            })
                            .when(acc_spec.export, |row| {
                                row.child(
                                    AppButton::new("std-acc-open-export")
                                        .outline()
                                        .small()
                                        .disabled(all_accounts.is_empty())
                                        .icon(IconName::Upload)
                                        .label(t("导出"))
                                        .on_click(move |_, _, cx| {
                                            st_open_exp.update(cx, |s, cx| {
                                                s.open_standard_plugin_export_modal(cx)
                                            });
                                        }),
                                )
                            })
                            .child(
                                AppButton::new("std-acc-refresh-all")
                                    .outline()
                                    .small()
                                    .disabled(loading || all_accounts.is_empty())
                                    .icon(IconName::RefreshCw)
                                    .label(if loading {
                                        t("刷新中…")
                                    } else {
                                        t("刷新配额")
                                    })
                                    .tooltip(t("刷新全部配额"))
                                    .on_click(move |_, _, cx| {
                                        st_refresh_all.update(cx, |s, cx| {
                                            s.refresh_all_standard_plugin_quotas(cx)
                                        });
                                    }),
                            ),
                    ),
            )
            .child(panel_card(
                cx,
                div()
                    .v_flex()
                    .w_full()
                    .gap_4()
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_center()
                            .gap_2()
                            .child(
                                div().flex_1().child(
                                    Input::new(&self.search_input).prefix(
                                        Icon::new(IconName::Search)
                                            .with_size(gpui_kit::component::Size::Size(px(14.)))
                                            .text_color(cx.theme().muted_foreground),
                                    ),
                                ),
                            )
                            .when(has_search_query, |d| {
                                d.child(
                                    AppButton::new("std-acc-clear-search")
                                        .ghost()
                                        .small_icon()
                                        .icon(IconName::X)
                                        .tooltip(t("清除搜索"))
                                        .on_click(move |_, window, cx| {
                                            search_inp_clear.update(cx, |inp, cx| {
                                                inp.set_value("", window, cx);
                                            });
                                            st_clear_search.update(cx, |s, cx| {
                                                s.std_accounts_search_query.clear();
                                                cx.notify();
                                            });
                                        }),
                                )
                            }),
                    )
                    .child(if cards.is_empty() {
                        div()
                            .v_flex()
                            .w_full()
                            .p_5()
                            .rounded(px(10.))
                            .bg(cx.theme().secondary.opacity(0.24))
                            .border_1()
                            .border_color(cx.theme().border)
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .child(t("当前尚未添加任何账号")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t("点击上方 OAuth 登录按钮或导入按钮添加账号，各插件账号池已物理隔离保存。")),
                            )
                            .into_any_element()
                    } else {
                        div().v_flex().w_full().gap_3().children(cards).into_any_element()
                    }),
            ))
    }
}
