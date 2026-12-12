//! 通用标准服务商插件（`uiMode == "standard"`）Skills 技能仓库安装、启停与本地备份恢复视图。

use gpui_kit::assets::IconName;
use gpui_kit::component::{Icon, Sizable as _, StyledExt as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use swivox_backend::i18n::t;
use swivox_backend::phase4_rules::matches_management_query;
use swivox_plugin_api::StandardSkillRepoEntry;

use crate::store::{AppStore, PendingActionConfirm};
use crate::views::{avatar_badge, modal_content_overlay, panel_card};
use crate::widgets::{AppBadge, AppButton};

pub struct GeminiSkillsView {
    store: Entity<AppStore>,
    search_input: Entity<InputState>,
    repo_owner_input: Entity<InputState>,
    repo_name_input: Entity<InputState>,
    repo_branch_input: Entity<InputState>,
    repo_subdir_input: Entity<InputState>,
}

impl GeminiSkillsView {
    pub fn new(store: Entity<AppStore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("搜索 Skill 名称、ID、描述或仓库"))
        });
        let repo_owner_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("owner (如 anthropics)")));
        let repo_name_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("repo (如 skills)")));
        let repo_branch_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("main");
            s.set_value("main", window, cx);
            s
        });
        let repo_subdir_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("可选子目录，如 skills/.curated"))
        });

        let st_search = store.clone();
        cx.subscribe(&search_input, move |_, inp, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let q = inp.read(cx).value().to_string();
                st_search.update(cx, |s, cx| {
                    s.std_skills_search_query = q;
                    cx.notify();
                });
            }
        })
        .detach();

        cx.observe(&store, |_, _, cx| cx.notify()).detach();

        Self {
            store,
            search_input,
            repo_owner_input,
            repo_name_input,
            repo_branch_input,
            repo_subdir_input,
        }
    }

    pub fn render_modal_overlay(&self, entity: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        self.render_repos_modal(entity, cx)
    }

    fn render_repos_modal(&self, entity: &Entity<Self>, cx: &App) -> Option<AnyElement> {
        let (open, repos) = {
            let s = self.store.read(cx);
            (
                s.std_skills_repos_open,
                s.std_skills_snapshot
                    .as_ref()
                    .map(|p| p.repos.clone())
                    .unwrap_or_default(),
            )
        };
        if !open {
            return None;
        }
        let st_dismiss = self.store.clone();
        let st_close = self.store.clone();
        let ent_add = entity.clone();

        let repo_rows: Vec<AnyElement> = repos
            .into_iter()
            .map(|repo| {
                let key = repo.key();
                let key_del = key.clone();
                let repo_toggle = repo.clone();
                let st_sw = self.store.clone();
                let st_del = self.store.clone();
                div()
                    .h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .p_2p5()
                    .rounded(px(8.))
                    .bg(cx.theme().secondary.opacity(0.24))
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .text_xs()
                            .font_medium()
                            .truncate()
                            .child(key.clone()),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(
                                Switch::new(SharedString::from(format!("std-sk-repo-sw-{key}")))
                                    .checked(repo.enabled)
                                    .on_change(move |val, _, cx| {
                                        let mut next = repo_toggle.clone();
                                        next.enabled = *val;
                                        st_sw.update(cx, |s, cx| {
                                            s.upsert_standard_skill_repo_now(next, cx)
                                        });
                                    }),
                            )
                            .child(
                                AppButton::new(SharedString::from(format!(
                                    "std-sk-repo-del-{key}"
                                )))
                                .ghost()
                                .small_icon()
                                .icon(IconName::Trash)
                                .tooltip(t("删除"))
                                .on_click(move |_, _, cx| {
                                    let k = key_del.clone();
                                    st_del.update(cx, |s, cx| {
                                        s.request_action_confirm(
                                            PendingActionConfirm::DeleteStandardSkillRepo {
                                                key: k,
                                            },
                                            cx,
                                        );
                                    });
                                }),
                            ),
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
                    .flex_wrap()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(130.)).child(Input::new(&self.repo_owner_input)))
                    .child(div().w(px(140.)).child(Input::new(&self.repo_name_input)))
                    .child(div().w(px(90.)).child(Input::new(&self.repo_branch_input)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(130.))
                            .child(Input::new(&self.repo_subdir_input)),
                    )
                    .child(
                        AppButton::new("std-sk-repo-add")
                            .primary()
                            .small()
                            .icon(IconName::Plus)
                            .label(t("添加源"))
                            .on_click(move |_, window, cx| {
                                ent_add.update(cx, |v, cx| {
                                    let repo = StandardSkillRepoEntry {
                                        owner: v.repo_owner_input.read(cx).value().to_string(),
                                        name: v.repo_name_input.read(cx).value().to_string(),
                                        branch: v.repo_branch_input.read(cx).value().to_string(),
                                        subdir: v.repo_subdir_input.read(cx).value().to_string(),
                                        enabled: true,
                                    };
                                    v.store.update(cx, |s, cx| {
                                        s.upsert_standard_skill_repo_now(repo, cx)
                                    });
                                    v.repo_owner_input
                                        .update(cx, |st, cx| st.set_value("", window, cx));
                                    v.repo_name_input
                                        .update(cx, |st, cx| st.set_value("", window, cx));
                                });
                            }),
                    ),
            )
            .child(div().v_flex().w_full().gap_2().children(repo_rows))
            .into_any_element();

        Some(modal_content_overlay(
            cx,
            "modal-std-skill-repos",
            t("管理 Skill 仓库源"),
            None,
            px(640.),
            move |_, cx| {
                st_dismiss.update(cx, |s, cx| {
                    s.std_skills_repos_open = false;
                    cx.notify();
                });
            },
            content,
            vec![
                AppButton::new("std-sk-repo-close")
                    .outline()
                    .small()
                    .label(t("关闭"))
                    .on_click(move |_, _, cx| {
                        st_close.update(cx, |s, cx| {
                            s.std_skills_repos_open = false;
                            cx.notify();
                        });
                    })
                    .into_any_element(),
            ],
        ))
    }
}

impl Render for GeminiSkillsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (snap, loading, busy_id, query, filter_tab) = {
            let s = self.store.read(cx);
            (
                s.std_skills_snapshot.clone(),
                s.std_skills_loading,
                s.std_skills_busy_id.clone(),
                s.std_skills_search_query.clone(),
                s.std_skills_filter_tab,
            )
        };

        let skills_dir = snap
            .as_ref()
            .map(|s| s.skills_dir.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "skills".to_string());
        let all_skills = snap.as_ref().map(|s| s.skills.clone()).unwrap_or_default();
        let backups = snap.as_ref().map(|s| s.backups.clone()).unwrap_or_default();
        let installed_or_local_cnt = all_skills
            .iter()
            .filter(|s| s.installed || s.enabled)
            .count();
        let enabled_cnt = all_skills.iter().filter(|s| s.enabled).count();
        let update_cnt = all_skills.iter().filter(|s| s.update_available).count();

        let filtered: Vec<_> = all_skills
            .into_iter()
            .filter(|s| match filter_tab {
                "installed" => s.installed || s.enabled,
                "updates" => s.update_available,
                _ => true,
            })
            .filter(|s| {
                matches_management_query(&[&s.id, &s.name, &s.description, &s.repo_key], &query)
            })
            .collect();

        let tab_btns: Vec<AnyElement> = [
            ("all", t("全部")),
            (
                "installed",
                format!("{} ({installed_or_local_cnt})", t("已安装")),
            ),
            ("updates", format!("{} ({update_cnt})", t("可更新"))),
        ]
        .into_iter()
        .map(|(tk, lbl)| {
            let st = self.store.clone();
            AppButton::new(SharedString::from(format!("std-sk-tab-{tk}")))
                .outline()
                .small()
                .selected(filter_tab == tk)
                .label(lbl)
                .on_click(move |_, _, cx| {
                    st.update(cx, |s, cx| {
                        s.std_skills_filter_tab = tk;
                        cx.notify();
                    });
                })
                .into_any_element()
        })
        .collect();

        let list_el: AnyElement = if filtered.is_empty() {
            div()
                .p_5()
                .w_full()
                .rounded(px(10.))
                .bg(cx.theme().secondary.opacity(0.22))
                .border_1()
                .border_color(cx.theme().border)
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(if loading {
                    t("正在拉取远端 GitHub Skill 目录…")
                } else {
                    t("暂无匹配的 Skill。")
                })
                .into_any_element()
        } else {
            let cards: Vec<AnyElement> = filtered
                .into_iter()
                .map(|sk| {
                    let is_busy = busy_id.as_deref() == Some(sk.id.as_str());
                    let initial = sk
                        .name
                        .chars()
                        .next()
                        .unwrap_or('S')
                        .to_ascii_uppercase()
                        .to_string();
                    let id_inst = sk.id.clone();
                    let rk_inst = sk.repo_key.clone();
                    let rp_inst = sk.repo_path.clone();
                    let id_sw = sk.id.clone();
                    let id_un = sk.id.clone();
                    let nm_un = sk.name.clone();
                    let st_inst = self.store.clone();
                    let st_sw = self.store.clone();
                    let st_un = self.store.clone();

                    div()
                        .h_flex()
                        .flex_wrap()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .p_3p5()
                        .rounded(px(10.))
                        .bg(cx.theme().secondary.opacity(0.26))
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
                                                        .child(sk.name.clone()),
                                                )
                                                .child(AppBadge::secondary(sk.id.clone()))
                                                .when(!sk.installed && sk.enabled, |r| {
                                                    r.child(AppBadge::info("Local"))
                                                })
                                                .when(sk.update_available, |r| {
                                                    r.child(AppBadge::warn(t("有更新")))
                                                }),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .truncate()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(if sk.description.is_empty() {
                                                    t("暂无描述。")
                                                } else {
                                                    sk.description.clone()
                                                }),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .when(sk.installed && !sk.bundled, |r| {
                                    r.child(
                                        Switch::new(SharedString::from(format!(
                                            "std-sk-sw-{}",
                                            sk.id
                                        )))
                                        .checked(sk.enabled)
                                        .on_change(move |val, _, cx| {
                                            let id = id_sw.clone();
                                            let en = *val;
                                            st_sw.update(cx, |s, cx| {
                                                s.toggle_standard_skill_now(id, en, cx)
                                            });
                                        }),
                                    )
                                })
                                .when(
                                    (!sk.installed && !sk.repo_key.is_empty()) || sk.update_available,
                                    |r| {
                                        r.child(
                                            AppButton::new(SharedString::from(format!(
                                                "std-sk-inst-{}",
                                                sk.id
                                            )))
                                            .primary()
                                            .small()
                                            .disabled(is_busy)
                                            .icon(IconName::Download)
                                            .label(if is_busy {
                                                t("安装中…")
                                            } else if sk.update_available {
                                                t("更新")
                                            } else {
                                                t("安装")
                                            })
                                            .on_click(move |_, _, cx| {
                                                let id = id_inst.clone();
                                                let rk = rk_inst.clone();
                                                let rp = rp_inst.clone();
                                                st_inst.update(cx, |s, cx| {
                                                    s.install_standard_skill_now(id, rk, rp, cx)
                                                });
                                            }),
                                        )
                                    },
                                )
                                .when(sk.installed && !sk.bundled, |r| {
                                    r.child(
                                        AppButton::new(SharedString::from(format!(
                                            "std-sk-un-{}",
                                            sk.id
                                        )))
                                        .ghost()
                                        .small_icon()
                                        .icon(IconName::Trash)
                                        .tooltip(t("卸载（自动移入备份区）"))
                                        .on_click(move |_, _, cx| {
                                            let id = id_un.clone();
                                            let name = nm_un.clone();
                                            st_un.update(cx, |s, cx| {
                                                s.request_action_confirm(
                                                    PendingActionConfirm::UninstallStandardSkill {
                                                        id,
                                                        name,
                                                    },
                                                    cx,
                                                );
                                            });
                                        }),
                                    )
                                }),
                        )
                        .into_any_element()
                })
                .collect();
            div().v_flex().w_full().gap_2p5().children(cards).into_any_element()
        };

        let st_repos = self.store.clone();
        let st_refresh = self.store.clone();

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
                                "{}：{installed_or_local_cnt}",
                                t("已安装")
                            )))
                            .child(AppBadge::good(format!("{}：{enabled_cnt}", t("启用中"))))
                            .child(AppBadge::outline(skills_dir)),
                    )
                    .child(
                        div()
                            .h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap_2()
                            .child(
                                AppButton::new("std-sk-open-repos")
                                    .outline()
                                    .small()
                                    .icon(IconName::FolderOpen)
                                    .label(t("仓库源管理"))
                                    .on_click(move |_, _, cx| {
                                        st_repos.update(cx, |s, cx| {
                                            s.std_skills_repos_open = true;
                                            cx.notify();
                                        });
                                    }),
                            )
                            .child(
                                AppButton::new("std-sk-refresh")
                                    .primary()
                                    .small()
                                    .disabled(loading)
                                    .icon(IconName::RefreshCw)
                                    .label(if loading {
                                        t("刷新中…")
                                    } else {
                                        t("刷新远端目录")
                                    })
                                    .on_click(move |_, _, cx| {
                                        st_refresh
                                            .update(cx, |s, cx| s.refresh_standard_skills(true, cx));
                                    }),
                            ),
                    ),
            )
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
                            .gap_3()
                            .child(
                                div().flex_1().min_w(px(220.)).child(
                                    Input::new(&self.search_input).prefix(
                                        Icon::new(IconName::Search)
                                            .with_size(gpui_kit::component::Size::Size(px(14.)))
                                            .text_color(cx.theme().muted_foreground),
                                    ),
                                ),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_1p5()
                                    .children(tab_btns),
                            ),
                    )
                    .child(list_el),
            ))
            .when(!backups.is_empty(), |root| {
                let b_rows: Vec<AnyElement> = backups
                    .into_iter()
                    .map(|bk| {
                        let bid_res = bk.backup_id.clone();
                        let lbl_res = format!("{} ({})", bk.skill_name, bk.backed_up_at);
                        let bid_del = bk.backup_id.clone();
                        let lbl_del = lbl_res.clone();
                        let st_res = self.store.clone();
                        let st_del = self.store.clone();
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
                                    .child(format!("{} · {}", bk.skill_name, bk.backed_up_at)),
                            )
                            .child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        AppButton::new(SharedString::from(format!(
                                            "std-sk-bk-res-{}",
                                            bk.backup_id
                                        )))
                                        .outline()
                                        .small()
                                        .icon(IconName::RotateCcw)
                                        .label(t("恢复"))
                                        .on_click(move |_, _, cx| {
                                            let bid = bid_res.clone();
                                            let lbl = lbl_res.clone();
                                            st_res.update(cx, |s, cx| {
                                                s.request_action_confirm(
                                                    PendingActionConfirm::RestoreStandardSkillBackup {
                                                        backup_id: bid,
                                                        label: lbl,
                                                    },
                                                    cx,
                                                );
                                            });
                                        }),
                                    )
                                    .child(
                                        AppButton::new(SharedString::from(format!(
                                            "std-sk-bk-del-{}",
                                            bk.backup_id
                                        )))
                                        .ghost()
                                        .small_icon()
                                        .icon(IconName::Trash)
                                        .tooltip(t("删除"))
                                        .on_click(move |_, _, cx| {
                                            let bid = bid_del.clone();
                                            let lbl = lbl_del.clone();
                                            st_del.update(cx, |s, cx| {
                                                s.request_action_confirm(
                                                    PendingActionConfirm::DeleteStandardSkillBackup {
                                                        backup_id: bid,
                                                        label: lbl,
                                                    },
                                                    cx,
                                                );
                                            });
                                        }),
                                    ),
                            )
                            .into_any_element()
                    })
                    .collect();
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
                                .child(t("已卸载 Skill 备份恢复区")),
                        )
                        .children(b_rows),
                ))
            })
    }
}
