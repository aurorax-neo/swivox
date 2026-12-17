use gpui_kit::assets::IconName;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::*;
use swivox_backend::commands::OverviewPayload;
use swivox_backend::gemini_commands::StandardPluginWorkspaceSnapshot;
use swivox_backend::i18n::{Language, t, tf};
use swivox_backend::runtime_health::ServiceState;

use crate::routes::Route;
use crate::store::AppStore;
use crate::views::{health_item_row, panel_card};
use crate::widgets::AppButton;

struct HealthCardData {
    title: String,
    detail: String,
    status: String,
    ok: bool,
}

fn build_codex_health_items(overview: Option<&OverviewPayload>) -> Vec<HealthCardData> {
    let conversion_detail = overview
        .and_then(|ov| ov.runtime_health.protocol_conversion_enabled)
        .map(|enabled| {
            if enabled {
                t("协议转换已启用")
            } else {
                t("协议转换未启用")
            }
        });

    let service_item =
        |title: String, state: Option<&ServiceState>, extra: Option<String>| -> HealthCardData {
            match state {
                Some(st) => {
                    let mut parts = Vec::new();
                    if let Some(addr) = &st.address
                        && !addr.is_empty()
                    {
                        parts.push(addr.clone());
                    }
                    let msg = t(st.message);
                    if !msg.is_empty() {
                        parts.push(msg);
                    }
                    if let Some(ext) = extra
                        && !ext.is_empty()
                    {
                        parts.push(ext);
                    }
                    HealthCardData {
                        title,
                        status: st.status.to_string(),
                        ok: matches!(st.status, "running" | "connected" | "disabled"),
                        detail: parts.join(" · "),
                    }
                }
                None => HealthCardData {
                    title,
                    status: "not_checked".to_string(),
                    ok: false,
                    detail: t("等待状态检查"),
                },
            }
        };

    let codex_version = overview.and_then(|ov| ov.codex_version.clone());
    let version_card = HealthCardData {
        title: t("Codex 版本"),
        status: if codex_version.is_some() {
            "ok".to_string()
        } else {
            "not_checked".to_string()
        },
        ok: codex_version.is_some(),
        detail: codex_version.unwrap_or_else(|| t("未检测到 Codex 应用版本。")),
    };

    let app_card = HealthCardData {
        title: t("Codex 应用"),
        status: overview
            .map(|ov| ov.codex_app.status.clone())
            .unwrap_or_else(|| "not_checked".to_string()),
        ok: overview.is_some_and(|ov| ov.codex_app.status == "found"),
        detail: overview
            .and_then(|ov| ov.codex_app.path.clone())
            .unwrap_or_else(|| t("尚未检查 Codex 应用路径。")),
    };

    let local_server_card = service_item(
        t("本地服务器状态"),
        overview.map(|ov| &ov.runtime_health.local_server),
        conversion_detail,
    );

    let debugger_card = service_item(
        t("调试连接状态"),
        overview.map(|ov| &ov.runtime_health.debugger),
        None,
    );

    vec![version_card, app_card, local_server_card, debugger_card]
}

fn build_standard_plugin_health_items(
    plugin_name: &str,
    snap: Option<&StandardPluginWorkspaceSnapshot>,
    lang: Language,
) -> Vec<HealthCardData> {
    let Some(ws) = snap else {
        return vec![HealthCardData {
            title: tf("{0} 插件子进程", &[plugin_name]),
            status: "starting".to_string(),
            ok: true,
            detail: t("正在通过 --stdio-rpc 连接独立服务商插件并拉取运行态…"),
        }];
    };

    let mut cards: Vec<HealthCardData> = ws
        .detect
        .health_cards
        .iter()
        .map(|c| {
            let title = if lang == Language::En && !c.title_en.is_empty() {
                c.title_en.clone()
            } else {
                c.title_zh.clone()
            };
            let ok = matches!(
                c.status.as_str(),
                "ok" | "ready" | "found" | "running" | "connected" | "installed"
            );
            HealthCardData {
                title,
                detail: t(&c.detail),
                status: c.status.clone(),
                ok,
            }
        })
        .collect();

    if cards.is_empty() {
        for tgt in &ws.detect.targets {
            let title = if lang == Language::En && !tgt.label_en.is_empty() {
                tgt.label_en.clone()
            } else {
                tgt.label_zh.clone()
            };
            cards.push(HealthCardData {
                title,
                status: if tgt.running {
                    "running".to_string()
                } else if tgt.found {
                    "found".to_string()
                } else {
                    "missing".to_string()
                },
                ok: tgt.found || tgt.running,
                detail: tgt
                    .path
                    .clone()
                    .unwrap_or_else(|| t("未检测到本机安装路径")),
            });
        }
        cards.push(HealthCardData {
            title: t("账号与隔离代理"),
            status: if ws.accounts.accounts.is_empty() {
                "not_checked".to_string()
            } else {
                "ready".to_string()
            },
            ok: !ws.accounts.accounts.is_empty(),
            detail: tf(
                "已保存 {0} 个账号",
                &[&ws.accounts.accounts.len().to_string()],
            ),
        });
    } else if cards.len() == 3 {
        let proxy_summary = if ws.accounts.effective_proxy_by_target.is_empty() {
            "system (direct)".to_string()
        } else {
            ws.accounts
                .effective_proxy_by_target
                .iter()
                .map(|(k, v)| format!("{k}: {}", t(v)))
                .collect::<Vec<_>>()
                .join(" · ")
        };
        cards.push(HealthCardData {
            title: t("免 TUN 隔离代理"),
            status: "ready".to_string(),
            ok: true,
            detail: proxy_summary,
        });
    }

    cards
}

fn render_2x2_health_panel(
    cx: &App,
    cards: Vec<HealthCardData>,
    store_refresh: Entity<AppStore>,
) -> Div {
    let mut rows = Vec::new();
    for pair in cards.chunks(2) {
        let mut row = div().h_flex().w_full().gap_3().items_stretch();
        for item in pair {
            row = row.child(
                health_item_row(
                    cx,
                    item.ok,
                    item.title.clone(),
                    item.detail.clone(),
                    &item.status,
                )
                .flex_1()
                .min_w_0()
                .h_full()
                .min_h(px(96.)),
            );
        }
        if pair.len() == 1 {
            row = row.child(div().flex_1());
        }
        rows.push(row);
    }

    panel_card(
        cx,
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
                    .gap_3()
                    .child(
                        div()
                            .text_base()
                            .font_semibold()
                            .text_color(cx.theme().foreground)
                            .child(t("健康检查")),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(t("概览只展示关键问题，具体配置在对应页面处理")),
                            )
                            .child(
                                AppButton::new("overview-refresh")
                                    .outline()
                                    .small_icon()
                                    .icon(IconName::RefreshCw)
                                    .tooltip(t("刷新状态"))
                                    .on_click(move |_, _, cx| {
                                        store_refresh.update(cx, |s, cx| s.refresh_current(cx));
                                    }),
                            ),
                    ),
            )
            .child(div().v_flex().w_full().gap_3().children(rows)),
    )
}

pub fn render_overview(store: &Entity<AppStore>, cx: &App) -> AnyElement {
    let data = store.read(cx);
    let active_tool = data.active_tool.clone();

    if active_tool.is_empty() {
        let st_goto = store.clone();
        return panel_card(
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
                        .child(t("当前尚未安装或开启任何服务商插件")),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(t("请前往「插件中心」按需下载安装官方插件或导入第三方插件包。")),
                )
                .child(
                    AppButton::new("ov-goto-plugin-center")
                        .primary()
                        .small()
                        .icon(IconName::LayoutGrid)
                        .label(t("打开插件中心"))
                        .on_click(move |_, _, cx| {
                            st_goto.update(cx, |s, cx| s.navigate(Route::PluginCenter, cx));
                        }),
                ),
        )
        .into_any_element();
    }

    if active_tool == "codex" {
        let cards = build_codex_health_items(data.overview.as_ref());
        render_2x2_health_panel(cx, cards, store.clone()).into_any_element()
    } else {
        let tool_name = data
            .tool_entries
            .iter()
            .find(|e| e.id == active_tool)
            .map(|e| e.name.clone())
            .unwrap_or_else(|| active_tool.clone());
        let snap = data
            .std_plugin_snapshot
            .as_ref()
            .filter(|s| s.plugin_id == active_tool);
        let cards = build_standard_plugin_health_items(&tool_name, snap, data.prefs.language);
        render_2x2_health_panel(cx, cards, store.clone()).into_any_element()
    }
}
