//! 顶栏的置顶开关：一枚渐变描边图标按钮，按下后窗口置顶、图标换成 `pin-off`。
//!
//! 样式库的 `GradientButton` 只收组件自带的那批图标，`pin` / `pin-off` 落在完整
//! Lucide 目录里，所以这里用它的公开外壳 [`gradient_shell`] 拼一枚同款中性按钮；
//! 按下 / 悬停状态自己持有，指针掠过按钮只重绘这一枚，不带着整页 (含表格) 一起重绘。

use crate::platform;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{
    Button, ButtonCustomVariant, ButtonRounded, ButtonVariants as _,
};
use gpui_kit::component::{ActiveTheme as _, Icon};
use gpui_kit::*;
use gpui_kit_skeuomorph::{GradientButtonState, GradientOutlineSpec, RING_WIDTH, gradient_shell};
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

/// 置顶开关的通知回调：参数是目标状态，返回系统是否照做。
type OnToggle = Rc<dyn Fn(bool, &mut Window, &mut App) -> bool>;

/// 置顶开关。`on_toggle` 由外壳给：它去改窗口层级并回写状态栏，返回系统是否照做。
pub struct PinToggle {
    pinned: bool,
    state: Entity<GradientButtonState>,
    on_toggle: OnToggle,
    /// 共享状态实体的订阅：丢掉就会被取消。
    _state: Subscription,
}

impl PinToggle {
    /// 新建开关；`pinned` 是初始状态 (正常启动为 `false`，截图核对可由环境变量给定)。
    pub fn new(
        pinned: bool,
        on_toggle: impl Fn(bool, &mut Window, &mut App) -> bool + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = cx.new(|_| GradientButtonState::new());
        let subscription = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            pinned,
            state,
            on_toggle: Rc::new(on_toggle),
            _state: subscription,
        }
    }
}

impl Render for PinToggle {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let key = if self.pinned { "pin-off" } else { "pin" };
        let pressed = self.state.read(cx).is_pressed(key);
        let spec = GradientOutlineSpec::normal(cx.theme().mode.is_dark());
        let radius = cx.theme().radius;
        let fill = spec.fill;
        let foreground = spec.foreground_for(pressed);
        let (icon, tooltip) = if self.pinned {
            (IconName::PinOff, "取消置顶")
        } else {
            (IconName::Pin, "置顶窗口")
        };

        let button = Button::new(ElementId::Name(key.into()))
            .icon(Icon::new(icon))
            .tooltip(tooltip)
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
            .on_click(cx.listener(|this, _, window, cx| {
                let pinned = !this.pinned;
                // 系统没照做就保持原状：按钮显示的状态必须与窗口实际层级一致。
                if (this.on_toggle)(pinned, window, cx) {
                    this.pinned = pinned;
                    cx.notify();
                }
            }));

        gradient_shell(&self.state, key, spec.ring_pair(pressed), false, button, cx)
    }
}
