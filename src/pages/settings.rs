//! 设置界面：左侧导航 + 右侧主体。
//!
//! 导航条目的标题与主体标题同一套文案：现在只有「外部工具」一节，后续新增分类时
//! 只要往导航里加条目、往主体里加区块，布局不用改。

use crate::app::{AppView, ToolField};
use crate::pages::{section_desc, section_title};
use crate::theme::Palette;
use gpui_kit::component::input::Input;
use gpui_kit::component::{Sizable as _, Size, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit_skeuomorph::{
    DoubleBorderSpec, FOCUS_HALO_INSET, FOCUS_HALO_WIDTH, double_border_input_height,
};

impl AppView {
    pub(crate) fn settings_page(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .size_full()
            .child(self.settings_nav())
            .child(
                div()
                    .id("settings-body")
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.settings_scroll)
                    .px(px(20.))
                    .py(px(16.))
                    .child(self.tools_section(window, cx)),
            )
            .into_any_element()
    }

    fn settings_nav(&self) -> AnyElement {
        let palette = self.palette;
        v_flex()
            .w(px(190.))
            .h_full()
            .flex_shrink_0()
            .border_r_1()
            .border_color(palette.border)
            .p(px(10.))
            .gap(px(2.))
            .child(nav_entry("外部工具", palette))
            .into_any_element()
    }

    fn tools_section(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        v_flex()
            .w_full()
            .max_w(px(720.))
            .gap(px(6.))
            .child(section_title("外部工具", palette))
            .child(section_desc(
                "所需的外部工具会优先从环境变量中自动读取，亦可在下方手动重新指定",
                palette,
            ))
            .child(
                div()
                    .mt(px(12.))
                    .child(tool_field(&self.ffprobe, palette, window, cx)),
            )
            .child(
                div()
                    .mt(px(8.))
                    .child(tool_field(&self.mediainfo, palette, window, cx)),
            )
            .into_any_element()
    }
}

/// 一套组合：`text_sm` 标签 + 双层边框输入框 + 两个渐变描边按钮。
///
/// 高度口径来自样式库：外层上下各 1px 边框 + 内层上边框 1px + 元素 30px + 内层下边框
/// 1px = 34px，与 Medium 渐变描边按钮 (32px 按钮 + 1px 描边环) 齐平。
fn tool_field(
    field: &ToolField,
    palette: Palette,
    window: &Window,
    cx: &Context<AppView>,
) -> AnyElement {
    let spec = DoubleBorderSpec::normal(palette.dark);
    let focused = field.input.read(cx).focus_handle(cx).is_focused(window);
    let input_height = double_border_input_height(Size::Medium) - px(1.);
    let halo = palette.ring.opacity(0.5);

    v_flex()
        .w_full()
        .gap(px(4.))
        .child(
            div()
                .text_sm()
                .text_color(palette.text)
                .child(format!("{} 路径", field.tool.label())),
        )
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_w(px(0.))
                        .rounded(palette.radius)
                        .bg(spec.fill)
                        .border_1()
                        .border_color(spec.outer_for(focused))
                        .child(
                            div()
                                .border_t_1()
                                .border_color(spec.inner)
                                .border_b_1()
                                .border_color(spec.inner_bottom)
                                .bg(spec.fill)
                                .child(
                                    Input::new(&field.input)
                                        .appearance(false)
                                        .with_size(Size::Medium)
                                        .h(input_height)
                                        .px(px(8.))
                                        .py(px(0.))
                                        .text_color(spec.foreground),
                                ),
                        )
                        // 聚焦环画在外框外面：外层有 1px 边框，所以要比无边框控件再让
                        // 出一个边框宽 (FOCUS_HALO_INSET)。
                        .when(focused, |this| {
                            this.child(
                                div()
                                    .absolute()
                                    .top(-px(FOCUS_HALO_INSET))
                                    .left(-px(FOCUS_HALO_INSET))
                                    .right(-px(FOCUS_HALO_INSET))
                                    .bottom(-px(FOCUS_HALO_INSET))
                                    .rounded(palette.radius + px(FOCUS_HALO_INSET))
                                    .border(px(FOCUS_HALO_WIDTH))
                                    .border_color(halo),
                            )
                        }),
                )
                .child(field.browse.clone())
                .child(field.auto_button.clone()),
        )
        .into_any_element()
}

fn nav_entry(label: &'static str, palette: Palette) -> AnyElement {
    div()
        .h(px(30.))
        .w_full()
        .flex()
        .items_center()
        .px(px(10.))
        .rounded(palette.radius)
        .bg(palette.primary.opacity(0.12))
        .text_sm()
        .text_color(palette.primary)
        .child(label)
        .into_any_element()
}
