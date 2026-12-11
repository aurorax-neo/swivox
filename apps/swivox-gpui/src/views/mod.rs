pub mod about;
pub mod agent_cache;
pub mod antigravity_accounts;
pub mod antigravity_enhance;
pub mod enhance;
pub mod gemini_accounts;
pub mod gemini_enhance;
pub mod gemini_mcp;
pub mod gemini_skills;
pub mod lamplighter;
pub mod maintenance;
pub mod mcp;
pub mod multi_launch;
pub mod official_accounts;
pub mod overview;
pub mod plugin_center;
pub mod plugin_market;
pub mod relay;
pub mod relay_env;
pub mod sessions;
pub mod settings;
pub mod skills;
pub mod user_scripts;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::theme::ActiveTheme as _;
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::routes::{StatusTone, status_label, status_tone};
use crate::widgets::{AppBadge, AppButton};

const CHATGPT_SEED_SVG: &[u8] = include_bytes!("../../assets/chatgpt.svg");
const ANTIGRAVITY_SEED_SVG: &[u8] = include_bytes!("../../assets/antigravity.svg");
const GEMINI_SEED_SVG: &[u8] = include_bytes!("../../assets/gemini.svg");

/// 渲染插件品牌或自定义 `icon.svg` 矢量图标：
/// - 若已安装插件包内提供了 `icon.svg`（含第三方插件），按内容哈希去重驻留一次并直接走原生 SVG 渲染；
/// - 未安装的远程目录种子卡片回退至品牌图标，第三方无图标插件回退至 `IconName::Bot`。
pub fn plugin_svg_icon(plugin_id: &str, custom_svg: Option<&str>) -> Icon {
    if let Some(svg_raw) = custom_svg
        .map(str::trim)
        .filter(|s| s.starts_with("<svg") && s.len() <= 64 * 1024)
    {
        static INTERNED_SVGS: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashMap<String, &'static [u8]>>,
        > = std::sync::OnceLock::new();
        let cache = INTERNED_SVGS
            .get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
        if let Ok(mut guard) = cache.lock() {
            if let Some(bytes) = guard.get(svg_raw).copied() {
                return Icon::default().data(bytes);
            }
            if guard.len() < 128 {
                let leaked: &'static [u8] = Box::leak(svg_raw.as_bytes().to_vec().into_boxed_slice());
                guard.insert(svg_raw.to_string(), leaked);
                return Icon::default().data(leaked);
            }
        }
    }
    match plugin_id {
        "codex" => Icon::default().data(CHATGPT_SEED_SVG),
        "antigravity" => Icon::default().data(ANTIGRAVITY_SEED_SVG),
        "gemini" => Icon::default().data(GEMINI_SEED_SVG),
        _ => Icon::new(IconName::Bot),
    }
}

/// 对可能包含超长无空格 URL / JSON / Base64 / 错误堆栈的提示文本进行长度收敛与零宽软断行注入，
/// 防止 GPUI 单词不折行机制将连续 ASCII 串撑出弹窗或 Toast 卡片边界。
pub fn soft_wrap_long_text(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(trimmed.len().min(max_chars * 4));
    let mut visible_count = 0usize;
    let mut unbroken_ascii = 0usize;
    let mut truncated = false;

    for ch in trimmed.chars() {
        if visible_count >= max_chars {
            truncated = true;
            break;
        }
        if ch == '\r' {
            continue;
        }
        out.push(ch);
        visible_count += 1;

        if ch.is_whitespace() || !ch.is_ascii() {
            unbroken_ascii = 0;
        } else {
            unbroken_ascii += 1;
            let natural_break = matches!(
                ch,
                '/' | '?' | '&' | '=' | ':' | ',' | ';' | '-' | '_' | '.' | '}' | ']'
            ) && unbroken_ascii >= 12;
            if natural_break || unbroken_ascii >= 26 {
                out.push('\u{200B}');
                unbroken_ascii = 0;
            }
        }
    }

    if truncated {
        out.push('…');
    }
    out
}

/// 渲染全局统一居中遮罩二次确认弹窗（`deferred` + 全窗半透明遮罩 + `.occlude()`，0 布局位移）。
pub fn modal_dialog_overlay<F>(
    cx: &App,
    dialog_id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
    danger_border: bool,
    on_dismiss: F,
    actions: Vec<AnyElement>,
) -> AnyElement
where
    F: Fn(&mut Window, &mut App) + 'static,
{
    let dialog_id = dialog_id.into();
    let backdrop_id = SharedString::from(format!("{dialog_id}-backdrop"));
    let close_id = SharedString::from(format!("{dialog_id}-close"));
    let on_dismiss = std::rc::Rc::new(on_dismiss);
    let on_backdrop = on_dismiss.clone();
    let on_close = on_dismiss;

    let border_col = if danger_border {
        cx.theme().danger.opacity(0.65)
    } else {
        cx.theme().primary.opacity(0.55)
    };

    deferred(
        div()
            .id(backdrop_id)
            .occlude()
            .absolute()
            .inset_0()
            .bg(hsla(0.0, 0.0, 0.0, 0.54))
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .on_click(move |_, window, cx| {
                on_backdrop(window, cx);
            })
            .child(
                div()
                    .id(dialog_id)
                    .occlude()
                    .v_flex()
                    .w(px(740.))
                    .max_w_full()
                    .max_h_full()
                    .overflow_hidden()
                    .gap_4()
                    .p_5()
                    .rounded(px(12.))
                    .bg(cx.theme().popover)
                    .border_1()
                    .border_color(border_col)
                    .shadow_xl()
                    .on_click(|_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_base()
                                    .font_semibold()
                                    .text_color(cx.theme().foreground)
                                    .child(title.into()),
                            )
                            .child(
                                AppButton::new(close_id)
                                    .ghost()
                                    .small_icon()
                                    .icon(IconName::X)
                                    .on_click(move |_, window, cx| {
                                        on_close(window, cx);
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .max_h(px(360.))
                            .overflow_y_scrollbar()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(soft_wrap_long_text(body.into().as_ref(), 1200)),
                    )
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .flex_wrap()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .pt_1()
                            .children(actions),
                    ),
            ),
    )
    .with_priority(20)
    .into_any_element()
}

/// 渲染全局统一居中遮罩富内容弹窗（用于账号编辑、多选导出等复杂交互，`deferred` + 全窗半透明遮罩 + `.occlude()`）。
#[allow(clippy::too_many_arguments)]
pub fn modal_content_overlay<F>(
    cx: &App,
    dialog_id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    width: Pixels,
    on_dismiss: F,
    content: AnyElement,
    actions: Vec<AnyElement>,
) -> AnyElement
where
    F: Fn(&mut Window, &mut App) + 'static,
{
    let dialog_id = dialog_id.into();
    let backdrop_id = SharedString::from(format!("{dialog_id}-backdrop"));
    let close_id = SharedString::from(format!("{dialog_id}-close"));
    let on_dismiss = std::rc::Rc::new(on_dismiss);
    let on_backdrop = on_dismiss.clone();
    let on_close = on_dismiss;

    deferred(
        div()
            .id(backdrop_id)
            .occlude()
            .absolute()
            .inset_0()
            .bg(hsla(0.0, 0.0, 0.0, 0.54))
            .flex()
            .items_center()
            .justify_center()
            .p_6()
            .on_click(move |_, window, cx| {
                on_backdrop(window, cx);
            })
            .child(
                div()
                    .id(dialog_id)
                    .occlude()
                    .v_flex()
                    .w(width)
                    .max_w_full()
                    .max_h_full()
                    .overflow_hidden()
                    .gap_4()
                    .p_5()
                    .rounded(px(12.))
                    .bg(cx.theme().popover)
                    .border_1()
                    .border_color(cx.theme().primary.opacity(0.45))
                    .shadow_xl()
                    .on_click(|_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .items_start()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        div()
                                            .w_full()
                                            .truncate()
                                            .text_base()
                                            .font_semibold()
                                            .text_color(cx.theme().foreground)
                                            .child(title.into()),
                                    )
                                    .when_some(subtitle, |col, sub| {
                                        col.child(
                                            div()
                                                .w_full()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(sub),
                                        )
                                    }),
                            )
                            .child(
                                AppButton::new(close_id)
                                    .ghost()
                                    .small_icon()
                                    .icon(IconName::X)
                                    .on_click(move |_, window, cx| {
                                        on_close(window, cx);
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .v_flex()
                            .w_full()
                            .min_w_0()
                            .max_h(px(470.))
                            .overflow_y_scrollbar()
                            .child(content),
                    )
                    .child(
                        div()
                            .h_flex()
                            .w_full()
                            .flex_wrap()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .pt_1()
                            .children(actions),
                    ),
            ),
    )
    .with_priority(20)
    .into_any_element()
}

pub fn status_badge(status: &str) -> AppBadge {
    let label = status_label(status);
    match status_tone(status) {
        StatusTone::Good => AppBadge::good(label),
        StatusTone::Bad => AppBadge::bad(label),
        StatusTone::Warn => AppBadge::warn(label),
    }
}

pub fn avatar_badge(cx: &App, initial: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_shrink_0()
        .size(px(34.))
        .rounded(px(9.))
        .items_center()
        .justify_center()
        .bg(cx.theme().primary.opacity(0.14))
        .border_1()
        .border_color(cx.theme().primary.opacity(0.32))
        .text_color(cx.theme().primary)
        .font_semibold()
        .text_size(px(13.))
        .line_height(px(13.))
        .child(initial.into())
}

pub fn panel_card(cx: &App, children: impl IntoElement) -> Div {
    div()
        .v_flex()
        .w_full()
        .gap_4()
        .p_5()
        .rounded(px(12.))
        .bg(cx.theme().background)
        .border_1()
        .border_color(cx.theme().border)
        .child(children)
}

pub fn health_item_row(
    cx: &App,
    ok: bool,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    status: &str,
) -> Div {
    let icon_name = if ok {
        IconName::CircleCheck
    } else {
        IconName::Bell
    };
    let icon_color = if ok {
        cx.theme().success
    } else {
        cx.theme().warning
    };
    let border_tint = if ok {
        cx.theme().border
    } else {
        cx.theme().warning.opacity(0.45)
    };

    div()
        .h_flex()
        .w_full()
        .min_h(px(72.))
        .items_center()
        .justify_between()
        .gap_3()
        .p_3p5()
        .rounded(px(10.))
        .bg(cx.theme().secondary.opacity(0.35))
        .border_1()
        .border_color(border_tint)
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_3()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(icon_name).small().text_color(icon_color)),
                )
                .child(
                    div()
                        .v_flex()
                        .gap_1()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .text_color(cx.theme().foreground)
                                .child(title.into()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(detail.into()),
                        ),
                ),
        )
        .child(status_badge(status))
}
