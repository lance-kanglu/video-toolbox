//! 顶栏的双态渐变描边图标按钮：窗口置顶与左侧导航栏折叠都用它。
//!
//! 样式库的 `GradientButton` 只收组件默认图标集，且禁用态在构造时定死；这里照它的画法
//! 自己拼一枚同款中性按钮 (外层 1px 渐变描边 + 内层按钮压底色)，图标、提示语与禁用态
//! 都能随状态变。按下状态自己持有，指针掠过按钮只重绘这一枚，不带着整页一起重绘。

use crate::platform;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{
    Button, ButtonCustomVariant, ButtonRounded, ButtonVariants as _,
};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit_skeuomorph::{GradientOutlineSpec, RING_WIDTH};
use std::rc::Rc;

/// 启动时就置顶 (或明确取消置顶)，供截图核对置顶态。
pub const PINNED_ENV: &str = "VIDEO_TOOLBOX_PINNED";

/// 启动时是否置顶：`1` 与 `0` 分别走置顶与取消置顶两条窗口层调用。
pub fn startup_pinned(window: &Window) -> bool {
    let value = std::env::var(PINNED_ENV).ok();
    match value.as_deref().map(str::trim) {
        Some("1" | "true" | "on") => platform::set_always_on_top(window, true),
        Some("0" | "false" | "off") => platform::set_always_on_top(window, false),
        _ => false,
    }
}

/// 状态切换回调：参数是目标状态，返回系统是否照做 (`false` 时按钮保持原状)。
type OnToggle = Rc<dyn Fn(bool, &mut Window, &mut App) -> bool>;

/// 双态图标开关：`on` 决定挂哪一枚图标与提示语，按下后由回调决定是否切换。
pub struct IconToggle {
    on: bool,
    disabled: bool,
    icons: (IconName, IconName),
    tooltips: (&'static str, &'static str),
    on_toggle: OnToggle,
    pressed: bool,
}

impl IconToggle {
    /// 窗口置顶开关：图标 `pin` / `pin-off`。
    pub fn pin(
        pinned: bool,
        on_toggle: impl Fn(bool, &mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        Self::new(
            pinned,
            (IconName::Pin, IconName::PinOff),
            ("置顶窗口", "取消置顶"),
            on_toggle,
        )
    }

    /// 左侧导航栏折叠开关：图标 `panel-left-dashed` / `panel-left`。
    pub fn nav(
        collapsed: bool,
        on_toggle: impl Fn(bool, &mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        Self::new(
            collapsed,
            (IconName::PanelLeftDashed, IconName::PanelLeft),
            ("隐藏左侧导航栏", "显示左侧导航栏"),
            on_toggle,
        )
    }

    /// 新建开关；`on` 是初始状态，`icons` 与 `tooltips` 都按「关、开」顺序给。
    fn new(
        on: bool,
        icons: (IconName, IconName),
        tooltips: (&'static str, &'static str),
        on_toggle: impl Fn(bool, &mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        Self {
            on,
            disabled: false,
            icons,
            tooltips,
            on_toggle: Rc::new(on_toggle),
            pressed: false,
        }
    }

    /// 此刻是否处于「开」态。
    pub fn is_on(&self) -> bool {
        self.on
    }

    /// 由宿主同步禁用态 (例如导航开关在信息页不可用)；禁用时不接鼠标事件。
    pub fn set_disabled(&mut self, disabled: bool, cx: &mut Context<Self>) {
        if self.disabled != disabled {
            self.disabled = disabled;
            self.pressed = false;
            cx.notify();
        }
    }
}

impl Render for IconToggle {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = cx.theme().mode.is_dark();
        let radius = cx.theme().radius;
        let pressed = self.pressed && !self.disabled;
        let spec = if self.disabled {
            GradientOutlineSpec::disabled(dark)
        } else {
            GradientOutlineSpec::normal(dark)
        };
        let ring = spec.ring_pair(pressed);
        let fill = spec.fill;
        let foreground = spec.foreground_for(pressed);
        let (icon, tooltip) = if self.on {
            (self.icons.1, self.tooltips.1)
        } else {
            (self.icons.0, self.tooltips.0)
        };

        let view_id = ElementId::View(cx.entity_id());
        let ring_id = ElementId::Name(format!("{view_id}-ring").into());
        let mut button = Button::new(view_id)
            .icon(Icon::new(icon))
            .rounded(ButtonRounded::Size(radius - px(RING_WIDTH)))
            .bg(fill)
            .text_color(foreground)
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(fill)
                    .foreground(foreground)
                    .hover(spec.hover)
                    .active(spec.active),
            )
            .disabled(self.disabled)
            .on_click(cx.listener(|this, _, window, cx| {
                let target = !this.on;
                // 系统没照做就保持原状：按钮显示的状态必须与实际状态一致。
                if (this.on_toggle)(target, window, cx) {
                    this.on = target;
                    cx.notify();
                }
            }));
        // 禁用时不挂提示语：还能按的错觉不如干脆不提示。
        if !self.disabled {
            button = button.tooltip(tooltip);
        }

        div()
            .id(ring_id)
            .flex_shrink_0()
            .rounded(radius)
            .p(px(RING_WIDTH))
            .bg(linear_gradient(
                0.,
                linear_color_stop(ring.0, 0.),
                linear_color_stop(ring.1, 1.),
            ))
            .when(!self.disabled, |this| {
                this.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        if !this.pressed {
                            this.pressed = true;
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        if this.pressed {
                            this.pressed = false;
                            cx.notify();
                        }
                    }),
                )
                // 在按钮外面松手时 on_mouse_up 收不到，用 on_mouse_up_out 兜住。
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        if this.pressed {
                            this.pressed = false;
                            cx.notify();
                        }
                    }),
                )
            })
            .child(button)
    }
}
