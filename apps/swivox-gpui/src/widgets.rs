use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::Icon;
use gpui_kit::component::theme::{ActiveTheme as _, Theme};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// 校准平台 CJK 字体栈并同步注入 Swivox 品牌主色与控件（Checkbox / Switch / Selection）语义令牌。
/// 必须通过 `Theme::update` 写入以同步 `Theme::tokens` 与 `gpui_base`，避免复选框与开关出现白底白钩或轨道失配。
pub fn apply_cjk_typography(cx: &mut App) {
    let is_dark = cx.theme().is_dark();
    Theme::update(cx, |theme| {
        #[cfg(target_os = "macos")]
        {
            theme.font_family = SharedString::from("PingFang SC");
        }
        #[cfg(target_os = "windows")]
        {
            theme.font_family = SharedString::from("Microsoft YaHei UI");
        }

        let white = hsla(0.0, 0.0, 1.0, 1.0);
        if is_dark {
            let primary = hsla(232.0 / 360.0, 0.86, 0.62, 1.0);
            let primary_hover = hsla(232.0 / 360.0, 0.88, 0.67, 1.0);
            let primary_active = hsla(232.0 / 360.0, 0.84, 0.56, 1.0);
            let secondary = hsla(224.0 / 360.0, 0.16, 0.22, 1.0);
            let secondary_hover = hsla(224.0 / 360.0, 0.18, 0.27, 1.0);
            let secondary_active = hsla(224.0 / 360.0, 0.18, 0.31, 1.0);
            let secondary_fg = hsla(220.0 / 360.0, 0.20, 0.94, 1.0);
            let danger = hsla(0.0, 0.78, 0.54, 1.0);
            let danger_hover = hsla(0.0, 0.80, 0.59, 1.0);
            let danger_active = hsla(0.0, 0.76, 0.48, 1.0);
            let switch_off = hsla(224.0 / 360.0, 0.15, 0.31, 1.0);

            theme.primary = primary;
            theme.primary_hover = primary_hover;
            theme.primary_active = primary_active;
            theme.primary_foreground = white;
            theme.button_primary = primary;
            theme.button_primary_hover = primary_hover;
            theme.button_primary_active = primary_active;
            theme.button_primary_foreground = white;
            theme.secondary = secondary;
            theme.secondary_hover = secondary_hover;
            theme.secondary_active = secondary_active;
            theme.secondary_foreground = secondary_fg;
            theme.danger = danger;
            theme.danger_hover = danger_hover;
            theme.danger_active = danger_active;
            theme.danger_foreground = white;
            theme.ring = primary;
            theme.selection = primary.opacity(0.28);
            theme.switch = switch_off;
            theme.switch_thumb = white;

            theme.tokens.primary = primary.into();
            theme.tokens.primary_hover = primary_hover.into();
            theme.tokens.primary_active = primary_active.into();
            theme.tokens.primary_foreground = white.into();
            theme.tokens.button_primary = primary.into();
            theme.tokens.button_primary_hover = primary_hover.into();
            theme.tokens.button_primary_active = primary_active.into();
            theme.tokens.button_primary_foreground = white.into();
            theme.tokens.secondary = secondary.into();
            theme.tokens.secondary_hover = secondary_hover.into();
            theme.tokens.secondary_active = secondary_active.into();
            theme.tokens.secondary_foreground = secondary_fg.into();
            theme.tokens.danger = danger.into();
            theme.tokens.danger_hover = danger_hover.into();
            theme.tokens.danger_active = danger_active.into();
            theme.tokens.danger_foreground = white.into();
            theme.tokens.ring = primary.into();
            theme.tokens.selection = primary.opacity(0.28).into();
            theme.tokens.switch = switch_off.into();
            theme.tokens.switch_thumb = white.into();
        } else {
            let primary = hsla(232.0 / 360.0, 0.82, 0.56, 1.0);
            let primary_hover = hsla(232.0 / 360.0, 0.84, 0.51, 1.0);
            let primary_active = hsla(232.0 / 360.0, 0.84, 0.46, 1.0);
            let secondary = hsla(220.0 / 360.0, 0.22, 0.91, 1.0);
            let secondary_hover = hsla(220.0 / 360.0, 0.24, 0.86, 1.0);
            let secondary_active = hsla(220.0 / 360.0, 0.24, 0.82, 1.0);
            let secondary_fg = hsla(222.0 / 360.0, 0.28, 0.18, 1.0);
            let danger = hsla(0.0, 0.76, 0.52, 1.0);
            let danger_hover = hsla(0.0, 0.78, 0.47, 1.0);
            let danger_active = hsla(0.0, 0.78, 0.42, 1.0);
            let switch_off = hsla(220.0 / 360.0, 0.16, 0.78, 1.0);

            theme.primary = primary;
            theme.primary_hover = primary_hover;
            theme.primary_active = primary_active;
            theme.primary_foreground = white;
            theme.button_primary = primary;
            theme.button_primary_hover = primary_hover;
            theme.button_primary_active = primary_active;
            theme.button_primary_foreground = white;
            theme.secondary = secondary;
            theme.secondary_hover = secondary_hover;
            theme.secondary_active = secondary_active;
            theme.secondary_foreground = secondary_fg;
            theme.danger = danger;
            theme.danger_hover = danger_hover;
            theme.danger_active = danger_active;
            theme.danger_foreground = white;
            theme.ring = primary;
            theme.selection = primary.opacity(0.22);
            theme.switch = switch_off;
            theme.switch_thumb = white;

            theme.tokens.primary = primary.into();
            theme.tokens.primary_hover = primary_hover.into();
            theme.tokens.primary_active = primary_active.into();
            theme.tokens.primary_foreground = white.into();
            theme.tokens.button_primary = primary.into();
            theme.tokens.button_primary_hover = primary_hover.into();
            theme.tokens.button_primary_active = primary_active.into();
            theme.tokens.button_primary_foreground = white.into();
            theme.tokens.secondary = secondary.into();
            theme.tokens.secondary_hover = secondary_hover.into();
            theme.tokens.secondary_active = secondary_active.into();
            theme.tokens.secondary_foreground = secondary_fg.into();
            theme.tokens.danger = danger.into();
            theme.tokens.danger_hover = danger_hover.into();
            theme.tokens.danger_active = danger_active.into();
            theme.tokens.danger_foreground = white.into();
            theme.tokens.ring = primary.into();
            theme.tokens.selection = primary.opacity(0.22).into();
            theme.tokens.switch = switch_off.into();
            theme.tokens.switch_thumb = white.into();
        }
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppButtonVariant {
    #[default]
    Secondary,
    Primary,
    Outline,
    Ghost,
    Danger,
}

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type SelectHandler = Box<dyn Fn(&mut Window, &mut App)>;
type DismissHandler = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppButtonSize {
    #[default]
    Medium,
    Small,
    SmallIcon,
    RailIcon,
}

/// 像素级水平/垂直双向正居中的通用按钮组件（对齐原版 `components/ui/button.tsx`）。
#[derive(IntoElement)]
pub struct AppButton {
    id: ElementId,
    variant: AppButtonVariant,
    size: AppButtonSize,
    icon: Option<Icon>,
    label: Option<SharedString>,
    tooltip: Option<SharedString>,
    disabled: bool,
    selected: bool,
    on_click: Option<ClickHandler>,
}

impl AppButton {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            variant: AppButtonVariant::Secondary,
            size: AppButtonSize::Medium,
            icon: None,
            label: None,
            tooltip: None,
            disabled: false,
            selected: false,
            on_click: None,
        }
    }

    pub fn primary(mut self) -> Self {
        self.variant = AppButtonVariant::Primary;
        self
    }

    pub fn secondary(mut self) -> Self {
        self.variant = AppButtonVariant::Secondary;
        self
    }

    pub fn outline(mut self) -> Self {
        self.variant = AppButtonVariant::Outline;
        self
    }

    pub fn ghost(mut self) -> Self {
        self.variant = AppButtonVariant::Ghost;
        self
    }

    pub fn danger(mut self) -> Self {
        self.variant = AppButtonVariant::Danger;
        self
    }

    pub fn small(mut self) -> Self {
        self.size = AppButtonSize::Small;
        self
    }

    pub fn small_icon(mut self) -> Self {
        self.size = AppButtonSize::SmallIcon;
        self
    }

    pub fn rail_icon(mut self) -> Self {
        self.size = AppButtonSize::RailIcon;
        self
    }

    pub fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn tooltip(mut self, tooltip: impl Into<SharedString>) -> Self {
        self.tooltip = Some(tooltip.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for AppButton {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();

        let is_icon_only = matches!(
            self.size,
            AppButtonSize::SmallIcon | AppButtonSize::RailIcon
        );
        let (bg, fg, border, hover_bg) = if self.selected {
            if is_icon_only || self.variant == AppButtonVariant::Ghost {
                (
                    theme.primary.opacity(if theme.is_dark() { 0.20 } else { 0.14 }),
                    if is_icon_only {
                        theme.foreground
                    } else {
                        theme.primary
                    },
                    theme.primary.opacity(0.65),
                    theme.primary.opacity(0.26),
                )
            } else {
                (
                    theme.primary,
                    theme.primary_foreground,
                    theme.primary,
                    theme.primary.opacity(0.90),
                )
            }
        } else {
            match self.variant {
                AppButtonVariant::Primary => (
                    theme.primary,
                    theme.primary_foreground,
                    theme.primary,
                    theme.primary.opacity(0.88),
                ),
                AppButtonVariant::Secondary => (
                    theme.secondary,
                    theme.secondary_foreground,
                    theme.border,
                    if theme.is_dark() {
                        hsla(224.0 / 360.0, 0.18, 0.27, 1.0)
                    } else {
                        hsla(220.0 / 360.0, 0.24, 0.86, 1.0)
                    },
                ),
                AppButtonVariant::Outline => (
                    if theme.is_dark() {
                        hsla(224.0 / 360.0, 0.15, 0.16, 0.92)
                    } else {
                        hsla(0.0, 0.0, 1.0, 0.94)
                    },
                    theme.foreground,
                    theme.border,
                    theme.accent.opacity(0.72),
                ),
                AppButtonVariant::Ghost => (
                    theme.transparent,
                    theme.muted_foreground,
                    theme.transparent,
                    theme.accent.opacity(0.7),
                ),
                AppButtonVariant::Danger => (
                    theme.danger,
                    theme.danger_foreground,
                    theme.danger,
                    theme.danger.opacity(0.88),
                ),
            }
        };

        let has_border = matches!(
            self.variant,
            AppButtonVariant::Secondary | AppButtonVariant::Outline
        ) || (self.selected && self.variant == AppButtonVariant::Ghost);

        let (height, pad_x, gap_px, font_px, icon_px, radius_px, fixed_square) = match self.size {
            AppButtonSize::Medium => (px(32.), px(12.), px(6.), px(13.), px(15.), px(8.), false),
            AppButtonSize::Small => (px(29.), px(11.), px(5.5), px(12.5), px(14.), px(7.), false),
            AppButtonSize::SmallIcon => (px(29.), px(0.), px(0.), px(12.), px(14.), px(7.), true),
            AppButtonSize::RailIcon => (px(36.), px(0.), px(0.), px(13.), px(17.), px(9.), true),
        };

        let disabled = self.disabled;
        let hover_fg = if self.variant == AppButtonVariant::Ghost && !self.selected {
            theme.accent_foreground
        } else {
            fg
        };

        let mut el = div()
            .id(self.id)
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .h(height)
            .when(fixed_square, |d| d.w(height))
            .when(!fixed_square, |d| d.px(pad_x).gap(gap_px))
            .rounded(radius_px)
            .bg(bg)
            .text_color(fg)
            .when(has_border, |d| d.border_1().border_color(border))
            .when(disabled, |d| d.opacity(0.45).cursor_default())
            .when(!disabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                    .active(move |s| s.opacity(0.9))
            });

        if let Some(icon) = self.icon {
            el = el.child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .size(icon_px)
                    .items_center()
                    .justify_center()
                    .child(
                        icon.with_size(gpui_kit::component::Size::Size(icon_px))
                            .text_color(fg),
                    ),
            );
        }

        if let Some(label) = self.label {
            el = el.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .pt(px(0.5))
                    .whitespace_nowrap()
                    .font_medium()
                    .text_size(font_px)
                    .line_height(px(16.))
                    .child(label),
            );
        }

        if let Some(tip) = self.tooltip {
            el = el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx));
        }

        if !disabled
            && let Some(on_click) = self.on_click
        {
            el = el.on_click(move |ev, window, cx| on_click(ev, window, cx));
        }

        el
    }
}

/// 下拉选择浮层菜单单项定义。
pub struct AppSelectOption {
    pub id: SharedString,
    pub label: SharedString,
    pub selected: bool,
    pub on_select: SelectHandler,
}

impl AppSelectOption {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        selected: bool,
        on_select: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            selected,
            on_select: Box::new(on_select),
        }
    }
}

/// 左文右箭头的标准下拉选择器（展开时通过 `Popup` 渲染脱离文档流的顶层浮层菜单，绝不挤压页面布局）。
#[derive(IntoElement)]
pub struct AppSelectTrigger {
    id: ElementId,
    label: SharedString,
    disabled: bool,
    open: bool,
    on_click: Option<ClickHandler>,
    options: Vec<AppSelectOption>,
    on_dismiss: Option<DismissHandler>,
}

impl AppSelectTrigger {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            disabled: false,
            open: false,
            on_click: None,
            options: Vec::new(),
            on_dismiss: None,
        }
    }

    #[allow(dead_code)]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn open(mut self, open: bool) -> Self {
        self.open = open;
        self
    }

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }

    pub fn options(mut self, options: Vec<AppSelectOption>) -> Self {
        self.options = options;
        self
    }

    pub fn on_dismiss(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_dismiss = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for AppSelectTrigger {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let width_state =
            window.use_keyed_state((self.id.clone(), "dropdown-width"), cx, |_, _| px(230.));
        let theme = cx.theme();
        let border = if self.open {
            theme.primary.opacity(0.75)
        } else {
            theme.border
        };
        let disabled = self.disabled;
        let chevron = if self.open {
            IconName::ChevronUp
        } else {
            IconName::ChevronDown
        };

        let width_for_measure = width_state.clone();
        let mut el = div()
            .id(self.id.clone())
            .relative()
            .h_flex()
            .w_full()
            .h(px(30.))
            .px_3()
            .items_center()
            .justify_between()
            .gap_2()
            .rounded(px(7.))
            .bg(theme.background)
            .border_1()
            .border_color(border)
            .when(disabled, |d| d.opacity(0.5).cursor_default())
            .when(!disabled, |d| {
                d.cursor_pointer()
                    .hover(|s| s.bg(theme.accent.opacity(0.45)))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pt(px(0.5))
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .truncate()
                    .text_size(px(12.5))
                    .line_height(px(16.))
                    .text_color(theme.foreground)
                    .child(self.label),
            )
            .child(
                Icon::new(chevron)
                    .with_size(gpui_kit::component::Size::Size(px(14.)))
                    .text_color(if self.open {
                        theme.primary
                    } else {
                        theme.muted_foreground
                    }),
            )
            .child(
                canvas(
                    move |bounds, _, cx| {
                        if (*width_for_measure.read(cx) - bounds.size.width).abs() > px(0.5) {
                            width_for_measure.update(cx, |w, _| *w = bounds.size.width);
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );

        // 当浮层未展开时响应触发点击；展开状态下点击触发器本身属于浮层外部点击，由 on_mouse_down_out 统一收起，避免先关后开竞态。
        if !disabled
            && (!self.open || self.on_dismiss.is_none())
            && let Some(on_click) = self.on_click
        {
            el = el.on_click(move |ev, window, cx| on_click(ev, window, cx));
        }

        let mut popup = gpui_kit::base::Popup::new((self.id.clone(), "popup"), el)
            .w_full()
            .anchor(Anchor::TopLeft)
            .offset(px(4.));

        if self.open && !disabled && !self.options.is_empty() {
            let menu_width = (*width_state.read(cx)).max(px(160.));
            let fg = theme.foreground;
            let primary = theme.primary;
            let accent = theme.accent;
            let popover_bg = theme.popover;
            let popover_border = theme.border;
            let trigger_id = self.id.clone();

            let option_rows: Vec<AnyElement> = self
                .options
                .into_iter()
                .enumerate()
                .map(|(idx, opt)| {
                    let selected = opt.selected;
                    let on_select = opt.on_select;
                    div()
                        .id((
                            trigger_id.clone(),
                            SharedString::from(format!("opt-{idx}-{}", opt.id)),
                        ))
                        .h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_3()
                        .py_1p5()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(selected, |d| d.bg(primary.opacity(0.16)))
                        .hover(move |s| s.bg(accent.opacity(0.75)))
                        .on_click(move |_, window, cx| on_select(window, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .when(selected, |t| t.font_semibold())
                                .text_color(fg)
                                .child(opt.label),
                        )
                        .when(selected, |d| {
                            d.child(
                                Icon::new(IconName::Check)
                                    .with_size(gpui_kit::component::Size::Size(px(13.)))
                                    .text_color(primary),
                            )
                        })
                        .into_any_element()
                })
                .collect();

            let on_dismiss = self.on_dismiss;
            let menu_surface = div()
                .id((trigger_id, "dropdown-surface"))
                .w(menu_width)
                .max_h(px(260.))
                .overflow_y_scroll()
                .occlude()
                .v_flex()
                .gap_0p5()
                .p_1p5()
                .rounded(px(8.))
                .bg(popover_bg)
                .border_1()
                .border_color(popover_border)
                .shadow_lg()
                .when_some(on_dismiss, |d, dismiss| {
                    d.on_mouse_down_out(move |_, window, cx| {
                        dismiss(window, cx);
                    })
                })
                .children(option_rows);

            popup = popup.content(menu_surface);
        }

        popup
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppBadgeVariant {
    #[default]
    Secondary,
    Outline,
    Good,
    Warn,
    Bad,
    Info,
}

/// 像素级水平/垂直双向正居中的胶囊徽章组件。
#[derive(IntoElement)]
pub struct AppBadge {
    label: SharedString,
    variant: AppBadgeVariant,
}

impl AppBadge {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            variant: AppBadgeVariant::Secondary,
        }
    }

    pub fn good(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            variant: AppBadgeVariant::Good,
        }
    }

    pub fn warn(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            variant: AppBadgeVariant::Warn,
        }
    }

    pub fn bad(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            variant: AppBadgeVariant::Bad,
        }
    }

    pub fn info(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            variant: AppBadgeVariant::Info,
        }
    }

    pub fn secondary(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            variant: AppBadgeVariant::Secondary,
        }
    }

    pub fn outline(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            variant: AppBadgeVariant::Outline,
        }
    }
}

impl RenderOnce for AppBadge {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let (bg, fg, border) = match self.variant {
            AppBadgeVariant::Good => (
                theme.success.opacity(0.14),
                theme.success,
                theme.success.opacity(0.45),
            ),
            AppBadgeVariant::Warn => (
                theme.warning.opacity(0.14),
                theme.warning,
                theme.warning.opacity(0.45),
            ),
            AppBadgeVariant::Bad => (
                theme.danger.opacity(0.14),
                theme.danger,
                theme.danger.opacity(0.45),
            ),
            AppBadgeVariant::Info => (
                theme.info.opacity(0.14),
                theme.info,
                theme.info.opacity(0.45),
            ),
            AppBadgeVariant::Secondary => (
                theme.secondary,
                theme.secondary_foreground,
                theme.border.opacity(0.7),
            ),
            AppBadgeVariant::Outline => (theme.transparent, theme.foreground, theme.border),
        };

        div()
            .flex()
            .flex_row()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .h(px(22.))
            .px(px(9.))
            .pt(px(0.5))
            .rounded_full()
            .border_1()
            .bg(bg)
            .border_color(border)
            .text_color(fg)
            .font_semibold()
            .text_size(px(11.))
            .line_height(px(14.))
            .whitespace_nowrap()
            .child(self.label)
    }
}
