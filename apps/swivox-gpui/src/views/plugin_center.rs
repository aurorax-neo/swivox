//! Swivox 插件中心（Plugin Center）原生 GPUI 视图。
//!
//! 职责：
//! - 从官方仓库（`aurorax-neo/swivox` GitHub Release / 分支 `plugins/index.json`）按需下载、升级、启停与卸载独立服务商插件；
//! - 支持第三方插件安装（HTTPS `.zip` 直链 + 可选 SHA-256、本地 `.zip` 压缩包、本地含 `plugin.json` 目录离线安装）与自定义仓库源（`~/.swivox/plugins/sources.json`）管理；
//! - 对所有非官方插件弹出首次信任风险确认弹窗，并在本地检测到已有账号数据时提示「安装后自动恢复」。

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use swivox_backend::i18n::{Language, t, tf};
use swivox_core::plugin_registry::PluginCatalogItem;
use swivox_plugin_api::{PluginHostCompatibility, PluginLifecycleState};

use crate::routes::Route;
use crate::store::{AppStore, PendingActionConfirm, PendingThirdPartyPluginTrust};
use crate::views::{modal_content_overlay, modal_dialog_overlay, panel_card, plugin_svg_icon};
use crate::widgets::{AppBadge, AppButton};

pub struct PluginCenterView {
    store: Entity<AppStore>,
    zip_url_input: Entity<InputState>,
    zip_sha256_input: Entity<InputState>,
    source_name_input: Entity<InputState>,
    source_url_input: Entity<InputState>,
}

impl PluginCenterView {
    pub fn new(store: Entity<AppStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let zip_url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://example.com/swivox-plugin-custom-macos-arm64.zip")
        });
        let zip_sha256_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("可选：64 位十六进制 SHA-256 校验值"))
        });
        let source_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("例如：社区第三方插件源")));
        let source_url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("https://raw.githubusercontent.com/owner/repo/main/plugins/index.json")
        });

        cx.observe(&store, |_, _, cx| cx.notify()).detach();

        Self {
            store,
            zip_url_input,
            zip_sha256_input,
            source_name_input,
            source_url_input,
        }
    }

    fn render_plugin_card(
        &self,
        cx: &App,
        item: &PluginCatalogItem,
        lang: Language,
    ) -> Div {
        let id = item.id.clone();
        let name = item.name.clone();
        let summary = if lang == Language::En && !item.summary_en.is_empty() {
            item.summary_en.clone()
        } else {
            item.summary_zh.clone()
        };
        let capabilities = if lang == Language::En && !item.capabilities_en.is_empty() {
            &item.capabilities_en
        } else {
            &item.capabilities_zh
        };

        let data = self.store.read(cx);
        let installing_this = data.plugin_installing_id.as_deref() == Some(id.as_str());
        let checking_this = data
            .plugin_installing_id
            .as_deref()
            == Some(format!("check:{id}").as_str());
        let rolling_back_this = data
            .plugin_installing_id
            .as_deref()
            == Some(format!("rollback:{id}").as_str());
        let any_busy = data.plugin_installing_id.is_some() || data.plugin_catalog_refreshing;

        let state_badge = match item.state {
            PluginLifecycleState::Enabled => AppBadge::good(t("已安装并开启")),
            PluginLifecycleState::Disabled => AppBadge::warn(t("已安装（已关闭）")),
            PluginLifecycleState::NotInstalled => AppBadge::secondary(t("未安装")),
        };

        let source_badge = if item.official {
            AppBadge::info(t("官方仓库"))
        } else {
            AppBadge::outline(t("第三方插件"))
        };

        let border_col = match item.state {
            PluginLifecycleState::Enabled => cx.theme().primary.opacity(0.45),
            PluginLifecycleState::Disabled => cx.theme().warning.opacity(0.4),
            PluginLifecycleState::NotInstalled => cx.theme().border,
        };

        let host_badge = if !item.state.is_installed() {
            if item.has_legacy_data {
                AppBadge::info(t("检测到本地已有账号数据，安装后自动恢复"))
            } else {
                AppBadge::outline(t("按需下载"))
            }
        } else if item.host_client.found {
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
            .map(|cap| AppBadge::secondary(cap.clone()).into_any_element())
            .collect();

        let platform_label = item.supported_platforms.join(" / ");
        let mut host_req_parts = vec![format!("{}: {platform_label}", t("支持平台"))];
        if let Some(ref min_h) = item.min_host_version {
            host_req_parts.push(tf("需 Swivox >= v{0}", &[min_h]));
        }
        if let Some(ref max_h) = item.max_host_version {
            host_req_parts.push(tf("兼容 Swivox <= v{0}", &[max_h]));
        }
        let subtitle_meta_line = host_req_parts.join("  ·  ");

        let changelog_text = if lang == Language::En {
            item.changelog_en
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| item.changelog_zh.as_deref().filter(|s| !s.trim().is_empty()))
                .map(str::to_string)
        } else {
            item.changelog_zh
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| item.changelog_en.as_deref().filter(|s| !s.trim().is_empty()))
                .map(str::to_string)
        };

        let blocked_badge_text: Option<String> =
            item.blocked_latest_version.as_ref().and_then(|bver| {
                match &item.host_compatibility {
                    PluginHostCompatibility::Compatible => None,
                    PluginHostCompatibility::RequiresHostUpgrade { required_min, .. } => {
                        Some(tf("新版 v{0} 需 Swivox >= v{1}", &[bver, required_min]))
                    }
                    PluginHostCompatibility::ExceedsMaxHost { supported_max, .. } => {
                        Some(tf("v{0} 最高支持 Swivox v{1}", &[bver, supported_max]))
                    }
                    PluginHostCompatibility::UnsupportedApiVersion { plugin_api, .. } => Some(tf(
                        "v{0} 需插件协议 API v{1}",
                        &[bver, &plugin_api.to_string()],
                    )),
                }
            });
        let needs_host_upgrade = matches!(
            item.host_compatibility,
            PluginHostCompatibility::RequiresHostUpgrade { .. }
        ) && item.blocked_latest_version.is_some();

        let st_install = self.store.clone();
        let st_update = self.store.clone();
        let st_open = self.store.clone();
        let st_enable = self.store.clone();
        let st_disable = self.store.clone();
        let st_uninstall = self.store.clone();
        let st_rollback = self.store.clone();
        let st_about = self.store.clone();

        let id_install = id.clone();
        let name_install = name.clone();
        let vendor_install = item.vendor.clone();
        let src_install = item.source_label.clone();
        let is_official = item.official;

        let id_update = id.clone();
        let id_open = id.clone();
        let id_enable = id.clone();
        let id_disable = id.clone();
        let id_uninstall = id.clone();
        let name_uninstall = name.clone();

        let update_ver = item.update_available.clone();
        let cur_plat = swivox_plugin_api::current_platform_target();
        let platform_supported = swivox_plugin_api::platform_list_supports_target(
            &item.supported_platforms,
            cur_plat,
        );
        let platform_ok = item.download_available || platform_supported;

        let mut left_actions: Vec<AnyElement> = Vec::new();
        let mut right_actions: Vec<AnyElement> = Vec::new();
        if needs_host_upgrade {
            left_actions.push(
                AppButton::new(SharedString::from(format!("plugin-host-upgrade-{id}")))
                    .outline()
                    .small()
                    .icon(IconName::ArrowRight)
                    .label(t("前往升级 Swivox"))
                    .on_click(move |_, _, cx| {
                        st_about.update(cx, |s, cx| s.navigate(Route::About, cx));
                    })
                    .into_any_element(),
            );
        }
        match item.state {
            PluginLifecycleState::NotInstalled => {
                if !platform_ok {
                    right_actions.push(
                        AppButton::new(SharedString::from(format!("plugin-unsup-{id}")))
                            .outline()
                            .small()
                            .disabled(true)
                            .label(t("当前平台暂不支持"))
                            .into_any_element(),
                    );
                } else if !item.host_compatibility.is_compatible()
                    && item.compatible_install_version.is_none()
                {
                    right_actions.push(
                        AppButton::new(SharedString::from(format!("plugin-incompat-{id}")))
                            .outline()
                            .small()
                            .disabled(true)
                            .label(t("需先升级 Swivox"))
                            .into_any_element(),
                    );
                } else {
                    let install_btn_label = if installing_this {
                        t("正在下载安装…")
                    } else if item.blocked_latest_version.is_some()
                        && let Some(ref compat_v) = item.compatible_install_version
                    {
                        tf("下载兼容版 v{0}", &[compat_v])
                    } else {
                        t("下载并安装")
                    };
                    right_actions.push(
                        AppButton::new(SharedString::from(format!("plugin-install-{id}")))
                            .primary()
                            .small()
                            .disabled(any_busy)
                            .icon(IconName::Download)
                            .label(install_btn_label)
                            .on_click(move |_, _, cx| {
                                let pid = id_install.clone();
                                if is_official {
                                    st_install.update(cx, |s, cx| {
                                        s.install_catalog_provider_plugin(pid, cx)
                                    });
                                } else {
                                    let pname = name_install.clone();
                                    let pvendor = vendor_install.clone();
                                    let psrc = src_install.clone();
                                    st_install.update(cx, |s, cx| {
                                        s.pending_3p_plugin_trust =
                                            Some(PendingThirdPartyPluginTrust::Catalog {
                                                plugin_id: pid,
                                                name: pname,
                                                vendor: pvendor,
                                                source_label: psrc,
                                            });
                                        cx.notify();
                                    });
                                }
                            })
                            .into_any_element(),
                    );
                }
            }
            PluginLifecycleState::Enabled => {
                if let Some(ref ver_txt) = update_ver {
                    let pname_upd = name.clone();
                    let pvendor_upd = item.vendor.clone();
                    let psrc_upd = item.source_label.clone();
                    left_actions.push(
                        AppButton::new(SharedString::from(format!("plugin-update-{id}")))
                            .secondary()
                            .small()
                            .disabled(any_busy)
                            .icon(IconName::Download)
                            .label(if installing_this {
                                t("正在更新…")
                            } else {
                                tf("更新至 v{0}", &[ver_txt])
                            })
                            .on_click(move |_, _, cx| {
                                let pid = id_update.clone();
                                if is_official {
                                    st_update.update(cx, |s, cx| {
                                        s.install_catalog_provider_plugin(pid, cx)
                                    });
                                } else {
                                    let pn = pname_upd.clone();
                                    let pv = pvendor_upd.clone();
                                    let ps = psrc_upd.clone();
                                    st_update.update(cx, |s, cx| {
                                        s.pending_3p_plugin_trust =
                                            Some(PendingThirdPartyPluginTrust::Catalog {
                                                plugin_id: pid,
                                                name: pn,
                                                vendor: pv,
                                                source_label: ps,
                                            });
                                        cx.notify();
                                    });
                                }
                            })
                            .into_any_element(),
                    );
                } else if item.download_available {
                    let st_chk_upd = self.store.clone();
                    let pid_chk_upd = id.clone();
                    left_actions.push(
                        AppButton::new(SharedString::from(format!("plugin-check-upd-{id}")))
                            .outline()
                            .small()
                            .disabled(any_busy)
                            .icon(IconName::RefreshCw)
                            .label(if checking_this {
                                t("检查更新中…")
                            } else {
                                t("检查更新")
                            })
                            .on_click(move |_, _, cx| {
                                let pid = pid_chk_upd.clone();
                                st_chk_upd.update(cx, |s, cx| {
                                    s.check_single_provider_plugin_update(pid, cx)
                                });
                            })
                            .into_any_element(),
                    );
                } else {
                    let st_local_upd = self.store.clone();
                    left_actions.push(
                        AppButton::new(SharedString::from(format!("plugin-local-upd-{id}")))
                            .outline()
                            .small()
                            .disabled(any_busy)
                            .icon(IconName::FolderOpen)
                            .label(t("本地包更新…"))
                            .on_click(move |_, _, cx| {
                                st_local_upd.update(cx, |s, cx| {
                                    s.pick_and_install_local_plugin_zip(cx)
                                });
                            })
                            .into_any_element(),
                    );
                }
                if let Some(ref rb_ver) = item.rollback_version {
                    let st_rb = st_rollback.clone();
                    let pid_rb = id.clone();
                    let pname_rb = name.clone();
                    let ver_rb = rb_ver.clone();
                    left_actions.push(
                        AppButton::new(SharedString::from(format!("plugin-rollback-{id}")))
                            .outline()
                            .small()
                            .disabled(any_busy)
                            .icon(IconName::RotateCcw)
                            .label(if rolling_back_this {
                                t("正在回退…")
                            } else {
                                tf("回退至 v{0}", &[rb_ver])
                            })
                            .on_click(move |_, _, cx| {
                                let action = PendingActionConfirm::RollbackProviderPlugin {
                                    plugin_id: pid_rb.clone(),
                                    name: pname_rb.clone(),
                                    target_version: ver_rb.clone(),
                                };
                                st_rb.update(cx, |s, cx| s.request_action_confirm(action, cx));
                            })
                            .into_any_element(),
                    );
                }
                right_actions.push(
                    AppButton::new(SharedString::from(format!("plugin-uninstall-{id}")))
                        .ghost()
                        .small_icon()
                        .disabled(any_busy)
                        .icon(IconName::Trash)
                        .tooltip(t("卸载插件"))
                        .on_click(move |_, _, cx| {
                            let pid = id_uninstall.clone();
                            let pname = name_uninstall.clone();
                            st_uninstall.update(cx, |s, cx| {
                                s.request_uninstall_provider_plugin(pid, pname, cx)
                            });
                        })
                        .into_any_element(),
                );
                right_actions.push(
                    AppButton::new(SharedString::from(format!("plugin-disable-{id}")))
                        .outline()
                        .small()
                        .disabled(any_busy)
                        .icon(IconName::PowerOff)
                        .label(t("关闭插件"))
                        .on_click(move |_, _, cx| {
                            let pid = id_disable.clone();
                            st_disable
                                .update(cx, |s, cx| s.toggle_provider_plugin(pid, false, cx));
                        })
                        .into_any_element(),
                );
                right_actions.push(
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
                );
            }
            PluginLifecycleState::Disabled => {
                if let Some(ref ver_txt) = update_ver {
                    let st_upd = self.store.clone();
                    let pid_upd = id.clone();
                    let pname_upd = name.clone();
                    let pvendor_upd = item.vendor.clone();
                    let psrc_upd = item.source_label.clone();
                    left_actions.push(
                        AppButton::new(SharedString::from(format!("plugin-update-dis-{id}")))
                            .secondary()
                            .small()
                            .disabled(any_busy)
                            .icon(IconName::Download)
                            .label(if installing_this {
                                t("正在更新…")
                            } else {
                                tf("更新至 v{0}", &[ver_txt])
                            })
                            .on_click(move |_, _, cx| {
                                let pid = pid_upd.clone();
                                if is_official {
                                    st_upd.update(cx, |s, cx| {
                                        s.install_catalog_provider_plugin(pid, cx)
                                    });
                                } else {
                                    let pn = pname_upd.clone();
                                    let pv = pvendor_upd.clone();
                                    let ps = psrc_upd.clone();
                                    st_upd.update(cx, |s, cx| {
                                        s.pending_3p_plugin_trust =
                                            Some(PendingThirdPartyPluginTrust::Catalog {
                                                plugin_id: pid,
                                                name: pn,
                                                vendor: pv,
                                                source_label: ps,
                                            });
                                        cx.notify();
                                    });
                                }
                            })
                            .into_any_element(),
                    );
                } else if item.download_available {
                    let st_chk_upd = self.store.clone();
                    let pid_chk_upd = id.clone();
                    left_actions.push(
                        AppButton::new(SharedString::from(format!("plugin-check-upd-dis-{id}")))
                            .outline()
                            .small()
                            .disabled(any_busy)
                            .icon(IconName::RefreshCw)
                            .label(if checking_this {
                                t("检查更新中…")
                            } else {
                                t("检查更新")
                            })
                            .on_click(move |_, _, cx| {
                                let pid = pid_chk_upd.clone();
                                st_chk_upd.update(cx, |s, cx| {
                                    s.check_single_provider_plugin_update(pid, cx)
                                });
                            })
                            .into_any_element(),
                    );
                } else {
                    let st_local_upd = self.store.clone();
                    left_actions.push(
                        AppButton::new(SharedString::from(format!("plugin-local-upd-dis-{id}")))
                            .outline()
                            .small()
                            .disabled(any_busy)
                            .icon(IconName::FolderOpen)
                            .label(t("本地包更新…"))
                            .on_click(move |_, _, cx| {
                                st_local_upd.update(cx, |s, cx| {
                                    s.pick_and_install_local_plugin_zip(cx)
                                });
                            })
                            .into_any_element(),
                    );
                }
                if let Some(ref rb_ver) = item.rollback_version {
                    let st_rb = st_rollback.clone();
                    let pid_rb = id.clone();
                    let pname_rb = name.clone();
                    let ver_rb = rb_ver.clone();
                    left_actions.push(
                        AppButton::new(SharedString::from(format!("plugin-rollback-dis-{id}")))
                            .outline()
                            .small()
                            .disabled(any_busy)
                            .icon(IconName::RotateCcw)
                            .label(if rolling_back_this {
                                t("正在回退…")
                            } else {
                                tf("回退至 v{0}", &[rb_ver])
                            })
                            .on_click(move |_, _, cx| {
                                let action = PendingActionConfirm::RollbackProviderPlugin {
                                    plugin_id: pid_rb.clone(),
                                    name: pname_rb.clone(),
                                    target_version: ver_rb.clone(),
                                };
                                st_rb.update(cx, |s, cx| s.request_action_confirm(action, cx));
                            })
                            .into_any_element(),
                    );
                }
                right_actions.push(
                    AppButton::new(SharedString::from(format!("plugin-uninstall-dis-{id}")))
                        .ghost()
                        .small_icon()
                        .disabled(any_busy)
                        .icon(IconName::Trash)
                        .tooltip(t("卸载插件"))
                        .on_click(move |_, _, cx| {
                            let pid = id_uninstall.clone();
                            let pname = name_uninstall.clone();
                            st_uninstall.update(cx, |s, cx| {
                                s.request_uninstall_provider_plugin(pid, pname, cx)
                            });
                        })
                        .into_any_element(),
                );
                right_actions.push(
                    AppButton::new(SharedString::from(format!("plugin-enable-{id}")))
                        .primary()
                        .small()
                        .disabled(any_busy)
                        .icon(IconName::Rocket)
                        .label(t("开启插件"))
                        .on_click(move |_, _, cx| {
                            let pid = id_enable.clone();
                            st_enable
                                .update(cx, |s, cx| s.toggle_provider_plugin(pid, true, cx));
                        })
                        .into_any_element(),
                );
            }
        }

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
                                        plugin_svg_icon(&id, item.icon_svg.as_deref())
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
                                            .child(AppBadge::outline(item.vendor.clone()))
                                            .child(AppBadge::secondary(format!(
                                                "v{}",
                                                item.version
                                            )))
                                            .child(source_badge)
                                            .when_some(item.update_available.clone(), |r, rv| {
                                                r.child(AppBadge::good(tf(
                                                    "可升级 v{0}",
                                                    &[&rv],
                                                )))
                                            })
                                            .when_some(blocked_badge_text, |r, warn_txt| {
                                                r.child(AppBadge::warn(warn_txt))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(subtitle_meta_line),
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
                                r.child(AppBadge::info(t(&extra)))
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
            .when_some(changelog_text, |card, log_txt| {
                card.child(
                    div()
                        .px_3()
                        .py_2()
                        .rounded(px(8.))
                        .bg(cx.theme().primary.opacity(0.06))
                        .border_1()
                        .border_color(cx.theme().primary.opacity(0.2))
                        .text_xs()
                        .text_color(cx.theme().foreground.opacity(0.88))
                        .child(format!("{}: {log_txt}", t("更新说明"))),
                )
            })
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
                    .pt_3()
                    .border_t_1()
                    .border_color(cx.theme().border.opacity(0.55))
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .children(left_actions),
                    )
                    .child(
                        div()
                            .h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .children(right_actions),
                    ),
            )
    }

    pub fn render_modal_overlay(&self, entity: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        self.render_third_party_trust_confirm(cx)
            .or_else(|| self.render_third_party_install_modal(entity, cx))
    }

    fn render_third_party_install_modal(
        &self,
        entity: &Entity<Self>,
        cx: &App,
    ) -> Option<AnyElement> {
        let (open, tab, sources, busy) = {
            let s = self.store.read(cx);
            (
                s.plugin_3p_modal_open,
                s.plugin_3p_modal_tab,
                s.plugin_sources.clone(),
                s.plugin_installing_id.is_some() || s.plugin_catalog_refreshing,
            )
        };
        if !open {
            return None;
        }

        let st_dismiss = self.store.clone();
        let st_close = self.store.clone();
        let st_tab_pkg = self.store.clone();
        let st_tab_src = self.store.clone();
        let st_pick_zip = self.store.clone();
        let st_pick_dir = self.store.clone();
        let ent_url = entity.clone();
        let ent_add_src = entity.clone();

        let tab_bar = div()
            .h_flex()
            .w_full()
            .items_center()
            .gap_2()
            .child(
                AppButton::new("pc-3p-tab-package")
                    .small()
                    .icon(IconName::Download)
                    .label(t("URL / 本地包离线安装"))
                    .map(|b| if tab == "package" { b.selected(true) } else { b.outline() })
                    .on_click(move |_, _, cx| {
                        st_tab_pkg.update(cx, |s, cx| {
                            s.plugin_3p_modal_tab = "package";
                            cx.notify();
                        });
                    }),
            )
            .child(
                AppButton::new("pc-3p-tab-sources")
                    .small()
                    .icon(IconName::Network)
                    .label(t("管理插件仓库源"))
                    .map(|b| if tab == "sources" { b.selected(true) } else { b.outline() })
                    .on_click(move |_, _, cx| {
                        st_tab_src.update(cx, |s, cx| {
                            s.plugin_3p_modal_tab = "sources";
                            cx.notify();
                        });
                    }),
            );

        let body: AnyElement = if tab == "sources" {
            let rows: Vec<AnyElement> = sources
                .into_iter()
                .map(|src| {
                    let sid = src.id.clone();
                    let st_del = self.store.clone();
                    div()
                        .h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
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
                                        .h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_semibold()
                                                .child(src.name.clone()),
                                        )
                                        .child(if src.official {
                                            AppBadge::good(t("官方默认"))
                                        } else {
                                            AppBadge::outline(t("自定义源"))
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .truncate()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(src.index_url.clone()),
                                ),
                        )
                        .when(!src.official, |row| {
                            row.child(
                                AppButton::new(SharedString::from(format!(
                                    "pc-del-src-{}",
                                    src.id
                                )))
                                .danger()
                                .small()
                                .disabled(busy)
                                .icon(IconName::Trash)
                                .label(t("移除"))
                                .on_click(move |_, _, cx| {
                                    let id_to_del = sid.clone();
                                    st_del.update(cx, |s, cx| {
                                        s.remove_custom_plugin_source(id_to_del, cx)
                                    });
                                }),
                            )
                        })
                        .into_any_element()
                })
                .collect();

            div()
                .v_flex()
                .w_full()
                .gap_3()
                .child(tab_bar)
                .child(
                    div()
                        .v_flex()
                        .w_full()
                        .gap_2()
                        .p_3()
                        .rounded(px(8.))
                        .bg(cx.theme().secondary.opacity(0.18))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .child(t("添加第三方插件仓库索引（index.json）")),
                        )
                        .child(Input::new(&self.source_name_input))
                        .child(Input::new(&self.source_url_input))
                        .child(
                            div()
                                .h_flex()
                                .w_full()
                                .justify_end()
                                .child(
                                    AppButton::new("pc-add-src-submit")
                                        .primary()
                                        .small()
                                        .disabled(busy)
                                        .icon(IconName::Plus)
                                        .label(t("添加插件源并刷新"))
                                        .on_click(move |_, window, cx| {
                                            ent_add_src.update(cx, |v, cx| {
                                                let name =
                                                    v.source_name_input.read(cx).value().to_string();
                                                let url =
                                                    v.source_url_input.read(cx).value().to_string();
                                                v.store.update(cx, |s, cx| {
                                                    s.add_custom_plugin_source(name, url, cx);
                                                });
                                                v.source_name_input.update(cx, |st, cx| {
                                                    st.set_value("", window, cx)
                                                });
                                                v.source_url_input.update(cx, |st, cx| {
                                                    st.set_value("", window, cx)
                                                });
                                            });
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .v_flex()
                        .w_full()
                        .max_h(px(260.))
                        .overflow_y_scrollbar()
                        .gap_2()
                        .children(rows),
                )
                .into_any_element()
        } else {
            div()
                .v_flex()
                .w_full()
                .gap_3p5()
                .child(tab_bar)
                .child(
                    div()
                        .v_flex()
                        .w_full()
                        .gap_2()
                        .p_3()
                        .rounded(px(8.))
                        .bg(cx.theme().secondary.opacity(0.18))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .child(t("方式一：通过 .zip 下载直链安装")),
                        )
                        .child(Input::new(&self.zip_url_input))
                        .child(Input::new(&self.zip_sha256_input))
                        .child(
                            div()
                                .h_flex()
                                .w_full()
                                .justify_end()
                                .child(
                                    AppButton::new("pc-install-url-submit")
                                        .primary()
                                        .small()
                                        .disabled(busy)
                                        .icon(IconName::Download)
                                        .label(t("从 URL 下载安装"))
                                        .on_click(move |_, _, cx| {
                                            ent_url.update(cx, |v, cx| {
                                                let url = v
                                                    .zip_url_input
                                                    .read(cx)
                                                    .value()
                                                    .trim()
                                                    .to_string();
                                                let sha = v
                                                    .zip_sha256_input
                                                    .read(cx)
                                                    .value()
                                                    .trim()
                                                    .to_string();
                                                if url.is_empty() {
                                                    v.store.update(cx, |s, cx| {
                                                        s.set_notice(
                                                            t("插件中心"),
                                                            t("请输入 .zip 插件包下载链接。"),
                                                            "failed",
                                                            cx,
                                                        );
                                                    });
                                                    return;
                                                }
                                                let sha_opt = (!sha.is_empty()).then_some(sha);
                                                v.store.update(cx, |s, cx| {
                                                    s.pending_3p_plugin_trust =
                                                        Some(PendingThirdPartyPluginTrust::Url {
                                                            url,
                                                            sha256: sha_opt,
                                                        });
                                                    cx.notify();
                                                });
                                            });
                                        }),
                                ),
                        ),
                )
                .child(
                    div()
                        .v_flex()
                        .w_full()
                        .gap_2p5()
                        .p_3()
                        .rounded(px(8.))
                        .bg(cx.theme().secondary.opacity(0.18))
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .child(t("方式二：从本地 .zip 压缩包或开发目录离线安装")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(t("插件包根目录须包含合法的 plugin.json（apiVersion: 1）及对应平台的 --stdio-rpc 可执行入口。")),
                        )
                        .child(
                            div()
                                .h_flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    AppButton::new("pc-pick-local-zip")
                                        .secondary()
                                        .small()
                                        .disabled(busy)
                                        .icon(IconName::FolderOpen)
                                        .label(t("选择本地 .zip 插件包…"))
                                        .on_click(move |_, _, cx| {
                                            st_pick_zip.update(cx, |s, cx| {
                                                s.pick_and_install_local_plugin_zip(cx)
                                            });
                                        }),
                                )
                                .child(
                                    AppButton::new("pc-pick-local-dir")
                                        .outline()
                                        .small()
                                        .disabled(busy)
                                        .icon(IconName::Folder)
                                        .label(t("选择本地插件目录…"))
                                        .on_click(move |_, _, cx| {
                                            st_pick_dir.update(cx, |s, cx| {
                                                s.pick_and_install_local_plugin_folder(cx)
                                            });
                                        }),
                                ),
                        ),
                )
                .into_any_element()
        };

        Some(modal_content_overlay(
            cx,
            "modal-plugin-center-3p",
            t("安装第三方插件与管理插件源"),
            Some(SharedString::from(t(
                "支持符合 Swivox Plugin API v1（--stdio-rpc JSON-RPC 2.0）的任意语言第三方插件包。",
            ))),
            px(640.),
            move |_, cx| {
                st_dismiss.update(cx, |s, cx| {
                    s.plugin_3p_modal_open = false;
                    cx.notify();
                });
            },
            body,
            vec![
                AppButton::new("pc-3p-close")
                    .outline()
                    .small()
                    .label(t("关闭"))
                    .on_click(move |_, _, cx| {
                        st_close.update(cx, |s, cx| {
                            s.plugin_3p_modal_open = false;
                            cx.notify();
                        });
                    })
                    .into_any_element(),
            ],
        ))
    }

    fn render_third_party_trust_confirm(&self, cx: &App) -> Option<AnyElement> {
        let pending = self.store.read(cx).pending_3p_plugin_trust.clone()?;
        let desc = match &pending {
            PendingThirdPartyPluginTrust::Catalog {
                name,
                vendor,
                source_label,
                ..
            } => tf(
                "即将从非官方插件源「{0}」下载并运行第三方插件「{1}」（作者：{2}）。第三方插件将以本机独立子进程方式运行，请仅安装你信任来源的插件包。",
                &[source_label, name, vendor],
            ),
            PendingThirdPartyPluginTrust::Url { url, .. } => tf(
                "即将从外部链接「{0}」下载并运行第三方插件包。第三方插件将以本机独立子进程方式运行，请确认该链接来源可信。",
                &[url],
            ),
            PendingThirdPartyPluginTrust::LocalPath { path } => tf(
                "即将从本地路径「{0}」安装并运行第三方插件包。第三方插件将以本机独立子进程方式运行，请确认该插件包来源可信。",
                &[&path.display().to_string()],
            ),
        };

        let st_dismiss = self.store.clone();
        let st_cancel = self.store.clone();
        let st_confirm = self.store.clone();

        Some(modal_dialog_overlay(
            cx,
            "modal-plugin-3p-trust-confirm",
            t("信任并安装第三方插件？"),
            desc,
            false,
            move |_, cx| {
                st_dismiss.update(cx, |s, cx| {
                    s.pending_3p_plugin_trust = None;
                    cx.notify();
                });
            },
            vec![
                AppButton::new("pc-3p-trust-cancel")
                    .outline()
                    .small()
                    .label(t("取消"))
                    .on_click(move |_, _, cx| {
                        st_cancel.update(cx, |s, cx| {
                            s.pending_3p_plugin_trust = None;
                            cx.notify();
                        });
                    })
                    .into_any_element(),
                AppButton::new("pc-3p-trust-ok")
                    .primary()
                    .small()
                    .icon(IconName::ShieldCheck)
                    .label(t("信任并继续安装"))
                    .on_click(move |_, _, cx| {
                        st_confirm.update(cx, |s, cx| s.confirm_third_party_plugin_install(cx));
                    })
                    .into_any_element(),
            ],
        ))
    }
}

impl Render for PluginCenterView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (lang, plugins, refreshing, installing_id) = {
            let data = self.store.read(cx);
            (
                data.prefs.language,
                data.provider_plugins.clone(),
                data.plugin_catalog_refreshing,
                data.plugin_installing_id.clone(),
            )
        };
        let total = plugins.len();
        let enabled_cnt = plugins
            .iter()
            .filter(|p| p.state == PluginLifecycleState::Enabled)
            .count();
        let installed_cnt = plugins.iter().filter(|p| p.state.is_installed()).count();
        let any_updatable_cnt = plugins
            .iter()
            .filter(|p| p.state.is_installed() && p.update_available.is_some())
            .count();
        let official_updatable_cnt = plugins
            .iter()
            .filter(|p| p.state.is_installed() && p.official && p.update_available.is_some())
            .count();
        let batch_updating = installing_id.as_deref() == Some("__batch_official__");
        let any_busy = installing_id.is_some() || refreshing;
        let host_ver = swivox_core::plugin_installer::HOST_VERSION;

        let st_update_all = self.store.clone();
        let st_3p = self.store.clone();
        let st_refresh = self.store.clone();

        let cards: Vec<AnyElement> = plugins
            .iter()
            .map(|item| self.render_plugin_card(cx, item, lang).into_any_element())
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
                                            .child(t("Swivox 插件中心")),
                                    )
                                    .child(AppBadge::outline(format!("v{host_ver}")))
                                    .child(AppBadge::good(tf(
                                        "已开启 {0} / {1}",
                                        &[&enabled_cnt.to_string(), &total.to_string()],
                                    )))
                                    .child(AppBadge::secondary(tf(
                                        "已安装 {0}",
                                        &[&installed_cnt.to_string()],
                                    )))
                                    .when(any_updatable_cnt > 0, |row| {
                                        row.child(AppBadge::info(tf(
                                            "可升级 {0}",
                                            &[&any_updatable_cnt.to_string()],
                                        )))
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t("按需安装、检查更新、回退或启停各服务商插件，也可导入第三方插件包；关闭或卸载后立即释放对应后台进程。")),
                            ),
                    )
                    .child(
                        div()
                            .h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .when(official_updatable_cnt > 0 || batch_updating, |bar| {
                                bar.child(
                                    AppButton::new("pc-update-all-official")
                                        .primary()
                                        .small()
                                        .disabled(any_busy)
                                        .icon(IconName::Download)
                                        .label(if batch_updating {
                                            t("正在批量更新…")
                                        } else {
                                            tf(
                                                "一键更新全部 ({0})",
                                                &[&official_updatable_cnt.to_string()],
                                            )
                                        })
                                        .on_click(move |_, _, cx| {
                                            st_update_all.update(cx, |s, cx| {
                                                s.update_all_official_provider_plugins(cx)
                                            });
                                        }),
                                )
                            })
                            .child(
                                AppButton::new("pc-refresh")
                                    .outline()
                                    .small()
                                    .disabled(any_busy)
                                    .icon(IconName::RefreshCw)
                                    .label(if refreshing {
                                        t("正在检查…")
                                    } else if installed_cnt == 0 {
                                        t("刷新目录")
                                    } else {
                                        t("检查更新")
                                    })
                                    .tooltip(if installed_cnt == 0 {
                                        t("从线上拉取官方与第三方插件目录")
                                    } else {
                                        t("刷新在线插件目录并检查所有已安装插件的远程更新状态")
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_refresh.update(cx, |s, cx| {
                                            s.refresh_provider_plugins_remote(true, cx);
                                        });
                                    }),
                            )
                            .child(
                                AppButton::new("pc-open-3p-modal")
                                    .secondary()
                                    .small()
                                    .icon(IconName::Plus)
                                    .label(t("安装第三方插件 / 插件源"))
                                    .on_click(move |_, _, cx| {
                                        st_3p.update(cx, |s, cx| {
                                            s.plugin_3p_modal_open = true;
                                            cx.notify();
                                        });
                                    }),
                            ),
                    ),
            ))
            .children(cards)
    }
}
