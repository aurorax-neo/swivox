//! 通用标准服务商插件（`uiMode == "standard"`）MCP Server 可视化管理与内置预设一键挂载视图。

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable as _, StyledExt as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use swivox_backend::i18n::{Language, t};
use swivox_backend::phase4_rules::matches_management_query;
use swivox_plugin_api::{StandardMcpKeyValue, StandardMcpServerEntry};

use crate::store::{AppStore, PendingActionConfirm};
use crate::views::{avatar_badge, modal_content_overlay, panel_card};
use crate::widgets::{AppBadge, AppButton};

pub struct GeminiMcpView {
    store: Entity<AppStore>,
    search_input: Entity<InputState>,
    json_import_textarea: Entity<TextareaState>,
    applied_seed_seq: u64,
    editor_is_new: bool,
    transport: String,
    enabled: bool,
    id_input: Entity<InputState>,
    command_input: Entity<InputState>,
    args_input: Entity<InputState>,
    cwd_input: Entity<InputState>,
    env_input: Entity<TextareaState>,
    url_input: Entity<InputState>,
    headers_input: Entity<TextareaState>,
}

impl GeminiMcpView {
    pub fn new(store: Entity<AppStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("搜索 MCP 标识、命令或 URL")));
        let json_import_textarea = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder(
                "{\n  \"mcpServers\": {\n    \"fetch\": { \"command\": \"uvx\", \"args\": [\"mcp-server-fetch\"] }\n  }\n}",
            )
        });
        let id_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("git / context7 / my-mcp"));
        let command_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("npx / uvx / /path/to/server"));
        let args_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("空格分隔参数，如：-y @upstash/context7-mcp"))
        });
        let cwd_input = cx.new(|cx| InputState::new(window, cx).placeholder(t("可选工作目录")));
        let env_input = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder("KEY=VALUE（每行一条环境变量，可选）")
        });
        let url_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t("http://127.0.0.1:28766/mcp（主对话需本地回环地址）"))
        });
        let headers_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("Authorization=Bearer xxx（每行一条请求头，可选）")
        });

        let st_search = store.clone();
        cx.subscribe(&search_input, move |_, inp, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let q = inp.read(cx).value().to_string();
                st_search.update(cx, |s, cx| {
                    s.std_mcp_search_query = q;
                    cx.notify();
                });
            }
        })
        .detach();

        cx.observe(&store, |_, _, cx| cx.notify()).detach();

        Self {
            store,
            search_input,
            json_import_textarea,
            applied_seed_seq: 0,
            editor_is_new: true,
            transport: "stdio".to_string(),
            enabled: true,
            id_input,
            command_input,
            args_input,
            cwd_input,
            env_input,
            url_input,
            headers_input,
        }
    }

    fn apply_seed_if_needed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((seq, entry, is_new)) = self.store.read(cx).std_mcp_editor_seed.clone() else {
            return;
        };
        if seq == self.applied_seed_seq {
            return;
        }
        self.applied_seed_seq = seq;
        self.editor_is_new = is_new;
        self.transport = if entry.transport.eq_ignore_ascii_case("http") {
            "http".to_string()
        } else {
            "stdio".to_string()
        };
        self.enabled = entry.enabled;
        self.id_input
            .update(cx, |st, cx| st.set_value(entry.id, window, cx));
        self.command_input
            .update(cx, |st, cx| st.set_value(entry.command, window, cx));
        self.args_input.update(cx, |st, cx| {
            st.set_value(entry.args.join(" "), window, cx);
        });
        self.cwd_input.update(cx, |st, cx| {
            st.set_value(entry.cwd.unwrap_or_default(), window, cx)
        });
        let env_str = entry
            .env
            .iter()
            .map(|kv| format!("{}={}", kv.key, kv.value))
            .collect::<Vec<_>>()
            .join("\n");
        self.env_input
            .update(cx, |st, cx| st.set_value(env_str, window, cx));
        self.url_input
            .update(cx, |st, cx| st.set_value(entry.url, window, cx));
        let hdr_str = entry
            .headers
            .iter()
            .map(|kv| format!("{}={}", kv.key, kv.value))
            .collect::<Vec<_>>()
            .join("\n");
        self.headers_input
            .update(cx, |st, cx| st.set_value(hdr_str, window, cx));
    }

    fn parse_kv_lines(raw: &str) -> Vec<StandardMcpKeyValue> {
        raw.lines()
            .filter_map(|line| {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    return None;
                }
                let (k, v) = trimmed.split_once('=')?;
                let key = k.trim();
                if key.is_empty() {
                    return None;
                }
                Some(StandardMcpKeyValue {
                    key: key.to_string(),
                    value: v.trim().to_string(),
                })
            })
            .collect()
    }

    fn collect_entry(&self, cx: &App) -> StandardMcpServerEntry {
        let id = self.id_input.read(cx).value().trim().to_string();
        let command = self.command_input.read(cx).value().trim().to_string();
        let args = self
            .args_input
            .read(cx)
            .value()
            .split_whitespace()
            .map(ToString::to_string)
            .collect();
        let cwd_raw = self.cwd_input.read(cx).value().trim().to_string();
        let env = Self::parse_kv_lines(&self.env_input.read(cx).value());
        let url = self.url_input.read(cx).value().trim().to_string();
        let headers = Self::parse_kv_lines(&self.headers_input.read(cx).value());

        StandardMcpServerEntry {
            id,
            transport: self.transport.clone(),
            command,
            args,
            env,
            cwd: (!cwd_raw.is_empty()).then_some(cwd_raw),
            url,
            headers,
            enabled: self.enabled,
            bundled_helper: false,
            ..Default::default()
        }
    }

    pub fn render_modal_overlay(&self, entity: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        let config_path = self
            .store
            .read(cx)
            .std_mcp_snapshot
            .as_ref()
            .map(|s| s.config_path.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "mcp_config.json".to_string());
        self.render_editor_modal(&config_path, entity, cx)
            .or_else(|| self.render_import_modal(entity, cx))
    }

    fn render_editor_modal(
        &self,
        config_path: &str,
        entity: &Entity<Self>,
        cx: &App,
    ) -> Option<AnyElement> {
        if !self.store.read(cx).std_mcp_editor_open {
            return None;
        }
        let is_stdio = !self.transport.eq_ignore_ascii_case("http");
        let st_dismiss = self.store.clone();
        let st_cancel = self.store.clone();
        let ent_stdio = entity.clone();
        let ent_http = entity.clone();
        let ent_save = entity.clone();

        let content = div()
            .v_flex()
            .w_full()
            .gap_3()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        AppButton::new("std-mcp-ed-stdio")
                            .small()
                            .label("Stdio")
                            .map(|b| if is_stdio { b.selected(true) } else { b.outline() })
                            .on_click(move |_, _, cx| {
                                ent_stdio.update(cx, |v, cx| {
                                    v.transport = "stdio".to_string();
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        AppButton::new("std-mcp-ed-http")
                            .small()
                            .label("HTTP / SSE")
                            .map(|b| if !is_stdio { b.selected(true) } else { b.outline() })
                            .on_click(move |_, _, cx| {
                                ent_http.update(cx, |v, cx| {
                                    v.transport = "http".to_string();
                                    cx.notify();
                                });
                            }),
                    ),
            )
            .child(Input::new(&self.id_input))
            .when(is_stdio, |col| {
                col.child(Input::new(&self.command_input))
                    .child(Input::new(&self.args_input))
                    .child(Input::new(&self.cwd_input))
                    .child(div().h(px(76.)).child(Textarea::new(&self.env_input)))
            })
            .when(!is_stdio, |col| {
                col.child(Input::new(&self.url_input))
                    .child(div().h(px(88.)).child(Textarea::new(&self.headers_input)))
            })
            .into_any_element();

        Some(modal_content_overlay(
            cx,
            "modal-std-mcp-editor",
            if self.editor_is_new {
                t("新建 MCP 服务器")
            } else {
                t("编辑 MCP 服务器")
            },
            Some(SharedString::from(config_path.to_string())),
            px(580.),
            move |_, cx| {
                st_dismiss.update(cx, |s, cx| {
                    s.std_mcp_editor_open = false;
                    cx.notify();
                });
            },
            content,
            vec![
                AppButton::new("std-mcp-ed-cancel")
                    .outline()
                    .small()
                    .label(t("取消"))
                    .on_click(move |_, _, cx| {
                        st_cancel.update(cx, |s, cx| {
                            s.std_mcp_editor_open = false;
                            cx.notify();
                        });
                    })
                    .into_any_element(),
                AppButton::new("std-mcp-ed-save")
                    .primary()
                    .small()
                    .icon(IconName::Check)
                    .label(t("保存"))
                    .on_click(move |_, _, cx| {
                        ent_save.update(cx, |v, cx| {
                            let entry = v.collect_entry(cx);
                            v.store
                                .update(cx, |s, cx| s.save_standard_mcp_entry(entry, cx));
                        });
                    })
                    .into_any_element(),
            ],
        ))
    }

    fn render_import_modal(&self, entity: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        if !self.store.read(cx).std_mcp_import_open {
            return None;
        }
        let st_dismiss = self.store.clone();
        let st_cancel = self.store.clone();
        let ent_import = entity.clone();

        let content = div()
            .v_flex()
            .w_full()
            .h(px(210.))
            .child(Textarea::new(&self.json_import_textarea))
            .into_any_element();

        Some(modal_content_overlay(
            cx,
            "modal-std-mcp-import",
            t("导入 MCP JSON"),
            Some(SharedString::from(t(
                "粘贴标准 {\"mcpServers\": { ... }} JSON，将无损合并至当前客户端 MCP 配置文件",
            ))),
            px(600.),
            move |_, cx| {
                st_dismiss.update(cx, |s, cx| {
                    s.std_mcp_import_open = false;
                    cx.notify();
                });
            },
            content,
            vec![
                AppButton::new("std-mcp-imp-cancel")
                    .outline()
                    .small()
                    .label(t("取消"))
                    .on_click(move |_, _, cx| {
                        st_cancel.update(cx, |s, cx| {
                            s.std_mcp_import_open = false;
                            cx.notify();
                        });
                    })
                    .into_any_element(),
                AppButton::new("std-mcp-imp-exec")
                    .primary()
                    .small()
                    .icon(IconName::Download)
                    .label(t("确认导入"))
                    .on_click(move |_, _, cx| {
                        ent_import.update(cx, |v, cx| {
                            let raw = v.json_import_textarea.read(cx).value().to_string();
                            v.store
                                .update(cx, |s, cx| s.import_standard_mcp_json(raw, cx));
                        });
                    })
                    .into_any_element(),
            ],
        ))
    }
}

impl Render for GeminiMcpView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_seed_if_needed(window, cx);
        let (snap, query, lang, syncing) = {
            let s = self.store.read(cx);
            (
                s.std_mcp_snapshot.clone(),
                s.std_mcp_search_query.clone(),
                s.prefs.language,
                s.std_mcp_syncing,
            )
        };

        let config_path = snap
            .as_ref()
            .map(|s| s.config_path.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "mcp_config.json".to_string());
        let supports_schema_sync = snap
            .as_ref()
            .is_some_and(|s| s.supports_schema_sync);
        let client_running = snap.as_ref().is_some_and(|s| s.client_running);
        let banner_tip = snap.as_ref().and_then(|s| {
            if lang == Language::En {
                s.banner_tip_en.clone().or_else(|| s.banner_tip_zh.clone())
            } else {
                s.banner_tip_zh.clone().or_else(|| s.banner_tip_en.clone())
            }
        });
        let presets = snap
            .as_ref()
            .map(|s| s.presets.clone())
            .unwrap_or_default();
        let has_presets = !presets.is_empty();
        let all_servers = snap
            .as_ref()
            .map(|s| s.servers.clone())
            .unwrap_or_default();
        let total_server_count = all_servers.len();
        let servers: Vec<_> = all_servers
            .into_iter()
            .filter(|srv| matches_management_query(&[&srv.id, &srv.command, &srv.url], &query))
            .collect();

        let preset_cards: Vec<AnyElement> = presets
            .into_iter()
            .map(|p| {
                let desc = if lang == Language::En && !p.description_en.is_empty() {
                    p.description_en
                } else {
                    p.description_zh
                };
                let pid = p.preset_id.clone();
                let st_mount = self.store.clone();
                div()
                    .h_flex()
                    .flex_wrap()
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
                            .min_w(px(220.))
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
                                            .child(p.preset_id.clone()),
                                    )
                                    .child(AppBadge::secondary(p.binary_name))
                                    .when(p.available, |r| {
                                        r.child(AppBadge::good(t("本机已检测")))
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(desc),
                            ),
                    )
                    .child(if p.installed {
                        AppButton::new(SharedString::from(format!("std-mcp-preset-{pid}")))
                            .secondary()
                            .small()
                            .disabled(true)
                            .icon(IconName::CircleCheck)
                            .label(t("已添加"))
                            .into_any_element()
                    } else {
                        AppButton::new(SharedString::from(format!("std-mcp-preset-{pid}")))
                            .outline()
                            .small()
                            .icon(IconName::Plus)
                            .label(t("一键添加"))
                            .on_click(move |_, _, cx| {
                                let id = pid.clone();
                                st_mount.update(cx, |s, cx| s.mount_standard_mcp_preset(id, cx));
                            })
                            .into_any_element()
                    })
                    .into_any_element()
            })
            .collect();

        let server_rows: AnyElement = if servers.is_empty() {
            div()
                .p_5()
                .w_full()
                .rounded(px(10.))
                .bg(cx.theme().secondary.opacity(0.22))
                .border_1()
                .border_color(cx.theme().border)
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(t("当前还没有托管的 MCP 服务器。可点击右上角「新建 MCP」或从下方官方预设一键添加。"))
                .into_any_element()
        } else {
            let rows: Vec<AnyElement> = servers
                .into_iter()
                .map(|srv| {
                    let sid_sw = srv.id.clone();
                    let sid_del = srv.id.clone();
                    let sid_sync = srv.id.clone();
                    let entry_edit = srv.clone();
                    let st_sw = self.store.clone();
                    let st_edit = self.store.clone();
                    let st_del = self.store.clone();
                    let st_sync_one = self.store.clone();
                    let is_http = srv.transport.eq_ignore_ascii_case("http");
                    let summary = if is_http {
                        srv.url.clone()
                    } else if srv.args.is_empty() {
                        srv.command.clone()
                    } else {
                        format!("{} {}", srv.command, srv.args.join(" "))
                    };
                    let status_badge_label = if lang == Language::En {
                        srv.status_badge_en
                            .clone()
                            .or_else(|| srv.status_badge_zh.clone())
                    } else {
                        srv.status_badge_zh
                            .clone()
                            .or_else(|| srv.status_badge_en.clone())
                    };
                    let status_tone = srv.status_tone.as_deref().unwrap_or("secondary");
                    let status_badge_el = status_badge_label.map(|lbl| match status_tone {
                        "good" => AppBadge::good(lbl),
                        "warn" => AppBadge::warn(lbl),
                        "bad" => AppBadge::bad(lbl),
                        "info" => AppBadge::info(lbl),
                        _ => AppBadge::secondary(lbl),
                    });
                    let warning_text = if lang == Language::En {
                        srv.warning_en.clone().or_else(|| srv.warning_zh.clone())
                    } else {
                        srv.warning_zh.clone().or_else(|| srv.warning_en.clone())
                    };
                    let initial = srv
                        .id
                        .chars()
                        .next()
                        .map(|c| c.to_uppercase().to_string())
                        .unwrap_or_else(|| "M".to_string());

                    div()
                        .h_flex()
                        .flex_wrap()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .p_3p5()
                        .rounded(px(10.))
                        .bg(cx.theme().secondary.opacity(0.28))
                        .border_1()
                        .border_color(cx.theme().border)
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
                                                        .text_sm()
                                                        .font_semibold()
                                                        .child(srv.id.clone()),
                                                )
                                                .child(if srv.enabled {
                                                    AppBadge::good(t("已启用"))
                                                } else {
                                                    AppBadge::secondary(t("已停用"))
                                                })
                                                .child(AppBadge::outline(if is_http {
                                                    "HTTP"
                                                } else {
                                                    "Stdio"
                                                }))
                                                .when(srv.bundled_helper, |r| {
                                                    r.child(AppBadge::info("Bundled Helper"))
                                                })
                                                .when_some(status_badge_el, |r, b| r.child(b)),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .truncate()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(summary),
                                        )
                                        .when_some(warning_text, |col, warn_msg| {
                                            col.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(cx.theme().warning)
                                                    .child(warn_msg),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap_2()
                                .child(
                                    Switch::new(SharedString::from(format!(
                                        "std-mcp-sw-{}",
                                        srv.id
                                    )))
                                    .checked(srv.enabled)
                                    .on_change(move |val, _, cx| {
                                        let id = sid_sw.clone();
                                        let en = *val;
                                        st_sw.update(cx, |s, cx| {
                                            s.toggle_standard_mcp_entry(id, en, cx)
                                        });
                                    }),
                                )
                                .when(supports_schema_sync, |row| {
                                    row.child(
                                        AppButton::new(SharedString::from(format!(
                                            "std-mcp-sync-{}",
                                            srv.id
                                        )))
                                        .ghost()
                                        .small_icon()
                                        .disabled(syncing)
                                        .icon(IconName::RefreshCw)
                                        .tooltip(t("探测并同步工具清单"))
                                        .on_click(move |_, _, cx| {
                                            let id = sid_sync.clone();
                                            st_sync_one.update(cx, |s, cx| {
                                                s.sync_standard_mcp_tools(Some(id), false, cx)
                                            });
                                        }),
                                    )
                                })
                                .child(
                                    AppButton::new(SharedString::from(format!(
                                        "std-mcp-edit-{}",
                                        srv.id
                                    )))
                                    .ghost()
                                    .small_icon()
                                    .icon(IconName::SquarePen)
                                    .tooltip(t("编辑"))
                                    .on_click(move |_, _, cx| {
                                        let e = entry_edit.clone();
                                        st_edit.update(cx, |s, cx| {
                                            s.open_edit_standard_mcp_editor(e, cx)
                                        });
                                    }),
                                )
                                .child(
                                    AppButton::new(SharedString::from(format!(
                                        "std-mcp-del-{}",
                                        srv.id
                                    )))
                                    .ghost()
                                    .small_icon()
                                    .icon(IconName::Trash)
                                    .tooltip(t("删除"))
                                    .on_click(move |_, _, cx| {
                                        let id = sid_del.clone();
                                        st_del.update(cx, |s, cx| {
                                            s.request_action_confirm(
                                                PendingActionConfirm::DeleteStandardMcpEntry { id },
                                                cx,
                                            );
                                        });
                                    }),
                                ),
                        )
                        .into_any_element()
                })
                .collect();
            div().v_flex().w_full().gap_2p5().children(rows).into_any_element()
        };

        let st_new = self.store.clone();
        let st_imp = self.store.clone();
        let st_ref = self.store.clone();
        let st_sync_all = self.store.clone();
        let st_sync_restart = self.store.clone();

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
                            .h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(AppBadge::secondary(format!(
                                "{}：{total_server_count}",
                                t("托管 MCP")
                            )))
                            .child(AppBadge::info(config_path)),
                    )
                    .child(
                        div()
                            .h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                AppButton::new("std-mcp-refresh")
                                    .outline()
                                    .small()
                                    .disabled(syncing)
                                    .icon(IconName::RefreshCw)
                                    .label(t("刷新"))
                                    .on_click(move |_, _, cx| {
                                        st_ref.update(cx, |s, cx| s.refresh_standard_mcp(cx));
                                    }),
                            )
                            .when(supports_schema_sync && total_server_count > 0, |bar| {
                                bar.child(
                                    AppButton::new("std-mcp-sync-all")
                                        .outline()
                                        .small()
                                        .disabled(syncing)
                                        .icon(IconName::RefreshCw)
                                        .label(if syncing {
                                            t("同步中...")
                                        } else {
                                            t("同步工具")
                                        })
                                        .on_click(move |_, _, cx| {
                                            st_sync_all.update(cx, |s, cx| {
                                                s.sync_standard_mcp_tools(None, false, cx)
                                            });
                                        }),
                                )
                                .when(client_running, |bar2| {
                                    bar2.child(
                                        AppButton::new("std-mcp-sync-restart")
                                            .secondary()
                                            .small()
                                            .disabled(syncing)
                                            .icon(IconName::RefreshCw)
                                            .label(if syncing {
                                                t("同步中...")
                                            } else {
                                                t("同步并重启生效")
                                            })
                                            .on_click(move |_, _, cx| {
                                                st_sync_restart.update(cx, |s, cx| {
                                                    s.sync_standard_mcp_tools(None, true, cx)
                                                });
                                            }),
                                    )
                                })
                            })
                            .child(
                                AppButton::new("std-mcp-open-import")
                                    .outline()
                                    .small()
                                    .icon(IconName::Download)
                                    .label(t("导入 JSON"))
                                    .on_click(move |_, _, cx| {
                                        st_imp.update(cx, |s, cx| {
                                            s.std_mcp_import_open = true;
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                AppButton::new("std-mcp-open-new")
                                    .primary()
                                    .small()
                                    .icon(IconName::Plus)
                                    .label(t("新建 MCP"))
                                    .on_click(move |_, _, cx| {
                                        st_new.update(cx, |s, cx| {
                                            s.open_new_standard_mcp_editor(cx)
                                        });
                                    }),
                            ),
                    ),
            )
            .when_some(banner_tip, |root, tip| {
                root.child(
                    div()
                        .w_full()
                        .p_3()
                        .rounded(px(10.))
                        .bg(cx.theme().secondary.opacity(0.24))
                        .border_1()
                        .border_color(cx.theme().border)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(tip),
                )
            })
            .child(panel_card(
                cx,
                div()
                    .v_flex()
                    .w_full()
                    .gap_3p5()
                    .child(
                        Input::new(&self.search_input).prefix(
                            Icon::new(IconName::Search)
                                .with_size(gpui_kit::component::Size::Size(px(14.)))
                                .text_color(cx.theme().muted_foreground),
                        ),
                    )
                    .child(server_rows),
            ))
            .when(has_presets, |root| {
                root.child(panel_card(
                    cx,
                    div()
                        .v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .child(t("常用 MCP 预设库")),
                        )
                        .children(preset_cards),
                ))
            })
    }
}
