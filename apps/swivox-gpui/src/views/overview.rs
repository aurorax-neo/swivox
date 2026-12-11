use gpui_kit::assets::IconName;
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::*;
use swivox_backend::commands::OverviewPayload;
use swivox_backend::gemini_commands::GeminiSnapshot;
use swivox_backend::i18n::{t, tf};
use swivox_backend::runtime_health::ServiceState;
use swivox_core::antigravity::AntigravitySnapshot;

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

fn build_antigravity_health_items(snap: Option<&AntigravitySnapshot>) -> Vec<HealthCardData> {
    let desktop_card = match snap {
        Some(s) if s.desktop_install.found => HealthCardData {
            title: t("Antigravity 桌面版"),
            status: if s.desktop_install.running {
                "running".to_string()
            } else {
                "found".to_string()
            },
            ok: true,
            detail: format!(
                "{}{}",
                s.desktop_install.app_or_exe_path.clone().unwrap_or_default(),
                s.desktop_install
                    .version
                    .as_ref()
                    .map(|v| format!(" · v{v}"))
                    .unwrap_or_default()
            ),
        },
        _ => HealthCardData {
            title: t("Antigravity 桌面版"),
            status: "missing".to_string(),
            ok: false,
            detail: t("未检测到 Antigravity 桌面版安装路径"),
        },
    };

    let ide_card = match snap {
        Some(s) if s.ide_install.found => HealthCardData {
            title: t("Antigravity IDE"),
            status: if s.ide_install.running {
                "running".to_string()
            } else {
                "found".to_string()
            },
            ok: true,
            detail: format!(
                "{}{}",
                s.ide_install.app_or_exe_path.clone().unwrap_or_default(),
                s.ide_install
                    .version
                    .as_ref()
                    .map(|v| format!(" · v{v}"))
                    .unwrap_or_default()
            ),
        },
        _ => HealthCardData {
            title: t("Antigravity IDE"),
            status: "not_checked".to_string(),
            ok: false,
            detail: t("未检测到 Antigravity IDE 安装路径（可选）"),
        },
    };

    let account_proxy_card = match snap {
        Some(s) => {
            let has_account = !s.accounts.is_empty()
                || s.live_desktop_email.is_some()
                || s.live_ide_email.is_some();
            let email = s
                .live_desktop_email
                .clone()
                .or_else(|| s.live_ide_email.clone())
                .unwrap_or_else(|| t("未检测到在线登录"));
            let desk_proxy = s
                .effective_desktop_proxy
                .clone()
                .unwrap_or_else(|| t("系统直连"));
            let ide_proxy = s
                .effective_ide_proxy
                .clone()
                .unwrap_or_else(|| t("系统直连"));
            HealthCardData {
                title: t("账号与免 TUN 隔离代理"),
                status: if has_account {
                    "ready".to_string()
                } else {
                    "not_checked".to_string()
                },
                ok: has_account,
                detail: format!("{email} · {}: {desk_proxy} · IDE: {ide_proxy}", t("桌面版")),
            }
        }
        None => HealthCardData {
            title: t("账号与免 TUN 代理"),
            status: "not_checked".to_string(),
            ok: false,
            detail: t("等待状态检查"),
        },
    };

    let fingerprint_card = match snap {
        Some(s) => {
            let has_profile = s.current_device_profile.is_some();
            let detail = match (&s.current_device_profile, s.has_device_baseline) {
                (Some(p), true) => format!(
                    "{} · ID {}",
                    t("已保存原始基线，单号独立指纹就绪"),
                    p.machine_id.chars().take(12).collect::<String>()
                ),
                (Some(p), false) => format!(
                    "{} · ID {}",
                    t("已读取设备指纹（尚未建立基线）"),
                    p.machine_id.chars().take(12).collect::<String>()
                ),
                (None, _) => t("切号时自动生成并绑定单号独立机器码"),
            };
            HealthCardData {
                title: t("设备指纹隔离保护"),
                status: if has_profile && s.has_device_baseline {
                    "ready".to_string()
                } else if has_profile {
                    "ok".to_string()
                } else {
                    "not_checked".to_string()
                },
                ok: has_profile,
                detail,
            }
        }
        None => HealthCardData {
            title: t("设备指纹隔离保护"),
            status: "not_checked".to_string(),
            ok: false,
            detail: t("等待状态检查"),
        },
    };

    vec![desktop_card, ide_card, account_proxy_card, fingerprint_card]
}

fn build_gemini_health_items(snap: Option<&GeminiSnapshot>) -> Vec<HealthCardData> {
    let app_card = match snap {
        Some(s) if s.installation.found => HealthCardData {
            title: "Google Gemini.app".to_string(),
            status: if s.installation.running {
                "running".to_string()
            } else {
                "found".to_string()
            },
            ok: true,
            detail: format!(
                "{}{}",
                s.installation.bundle_path.clone().unwrap_or_default(),
                s.installation
                    .version
                    .as_ref()
                    .map(|v| format!(" · v{v}"))
                    .unwrap_or_default()
            ),
        },
        _ => HealthCardData {
            title: "Google Gemini.app".to_string(),
            status: "missing".to_string(),
            ok: false,
            detail: t("未检测到 /Applications/Gemini.app 安装路径"),
        },
    };

    let code_mode_card = match snap {
        Some(s) if s.installation.agy_helper_path.is_some() => HealthCardData {
            title: "Code Mode (Helpers/agy)".to_string(),
            status: if s.installation.code_mode_agy_running {
                "running".to_string()
            } else {
                "ready".to_string()
            },
            ok: true,
            detail: format!(
                "{} · {} MCP Helpers",
                s.dot_gemini_dir,
                s.installation.bundled_mcp_helpers.len()
            ),
        },
        _ => HealthCardData {
            title: "Code Mode (Helpers/agy)".to_string(),
            status: "not_checked".to_string(),
            ok: false,
            detail: t("等待探测 Gemini.app/Contents/Helpers/agy"),
        },
    };

    let account_proxy_card = match snap {
        Some(s) => {
            let has_account = !s.state.accounts.is_empty();
            let active_email = s
                .state
                .active_account_id
                .as_deref()
                .and_then(|id| s.state.accounts.iter().find(|a| a.id == id))
                .or_else(|| s.state.accounts.first())
                .map(|a| a.email.clone())
                .unwrap_or_else(|| t("尚未添加 Google 账号"));
            let px = s
                .effective_launch_proxy
                .clone()
                .unwrap_or_else(|| t("系统直连"));
            HealthCardData {
                title: t("账号与免 TUN 隔离代理"),
                status: if has_account {
                    "ready".to_string()
                } else {
                    "not_checked".to_string()
                },
                ok: has_account,
                detail: format!("{active_email} · {px}"),
            }
        }
        None => HealthCardData {
            title: t("账号与免 TUN 隔离代理"),
            status: "not_checked".to_string(),
            ok: false,
            detail: t("等待状态检查"),
        },
    };

    let mcp_skills_card = HealthCardData {
        title: "MCP & Skills (~/.gemini/config)".to_string(),
        status: "ready".to_string(),
        ok: true,
        detail: t("支持 ~/.gemini/config/mcp_config.json（5 个官方内置预设）与 skills 软链管理"),
    };

    vec![app_card, code_mode_card, account_proxy_card, mcp_skills_card]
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
        return crate::views::plugin_center::render_plugin_center(store, cx).into_any_element();
    }

    if active_tool == "codex" {
        let cards = build_codex_health_items(data.overview.as_ref());
        render_2x2_health_panel(cx, cards, store.clone()).into_any_element()
    } else if active_tool == "antigravity" {
        let cards = build_antigravity_health_items(data.ag_snapshot.as_ref());
        render_2x2_health_panel(cx, cards, store.clone()).into_any_element()
    } else if active_tool == "gemini" {
        let cards = build_gemini_health_items(data.gemini_snapshot.as_ref());
        render_2x2_health_panel(cx, cards, store.clone()).into_any_element()
    } else {
        let tool = data
            .tool_entries
            .iter()
            .find(|entry| entry.id == active_tool);
        let tool_name = tool
            .map(|t_entry| t_entry.name.clone())
            .unwrap_or_else(|| t("工具"));
        let switchable = tool.is_some_and(|t_entry| t_entry.switchable);
        let relay_count = tool.map(|t_entry| t_entry.relay_count).unwrap_or(0);
        let home_dir = tool
            .map(|t_entry| t_entry.home_dir.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| t("未配置目录"));

        panel_card(
            cx,
            div()
                .v_flex()
                .w_full()
                .gap_4()
                .child(
                    div()
                        .v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_base()
                                .font_semibold()
                                .text_color(cx.theme().foreground)
                                .child(tf("{0} 状态", &[&tool_name])),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(t("该工具由它自己的页签管理")),
                        ),
                )
                .child(
                    div()
                        .v_flex()
                        .gap_3()
                        .child(health_item_row(
                            cx,
                            switchable,
                            t("配置切换"),
                            if switchable {
                                t("已接入，可在该工具页切换供应商。")
                            } else {
                                t("尚未接入配置切换。")
                            },
                            if switchable { "ok" } else { "not_checked" },
                        ))
                        .child(health_item_row(
                            cx,
                            relay_count > 0,
                            t("供应商"),
                            tf("{0} 个已保存", &[&relay_count.to_string()]),
                            if relay_count > 0 { "ok" } else { "not_checked" },
                        ))
                        .child(health_item_row(cx, true, t("配置目录"), home_dir, "ok")),
                ),
        )
        .into_any_element()
    }
}
