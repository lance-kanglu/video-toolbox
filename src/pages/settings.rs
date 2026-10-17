//! 设置界面：左侧导航 + 右侧主体。
//!
//! 导航条目的标题与主体标题同一套文案：现在只有「外部工具」一节，后续新增分类时
//! 只要往导航里加条目、往主体里加区块，布局不用改。

use crate::app::{AppView, ToolField};
use crate::pages::{section_desc, section_title};
use crate::theme::Palette;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;

/// 深色导航底色：比内容区的 #262626 再暗一档，与 demo 的侧栏一致。
const NAV_BG_DARK: u32 = 0x232323;

impl AppView {
    pub(crate) fn settings_page(&self, _window: &Window, _cx: &mut Context<Self>) -> AnyElement {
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
                    .pl(px(20.))
                    .pr(px(16.))
                    .py(px(16.))
                    .child(self.tools_section()),
            )
            .into_any_element()
    }

    fn settings_nav(&self) -> AnyElement {
        let palette = self.palette;
        let background: Hsla = if self.mode.is_dark() {
            rgb(NAV_BG_DARK).into()
        } else {
            palette.muted_bg
        };
        v_flex()
            .w(px(208.))
            .h_full()
            .flex_shrink_0()
            .bg(background)
            .border_r_1()
            .border_color(palette.border)
            .child(
                div()
                    .px(px(16.))
                    .pt(px(16.))
                    .pb(px(6.))
                    .text_base()
                    .font_weight(FontWeight::BOLD)
                    .text_color(palette.text)
                    .child("设置导航"),
            )
            .child(
                v_flex()
                    .flex_1()
                    .px(px(8.))
                    .pb(px(10.))
                    .gap(px(2.))
                    .child(nav_entry("外部工具", palette)),
            )
            .into_any_element()
    }

    fn tools_section(&self) -> AnyElement {
        let palette = self.palette;
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(section_title("外部工具", palette))
            .child(section_desc(
                "所需的外部工具会优先从环境变量中自动读取，亦可在下方手动重新指定",
                palette,
            ))
            .child(div().mt(px(12.)).child(tool_field(&self.ffprobe, palette)))
            .child(div().mt(px(8.)).child(tool_field(&self.mediainfo, palette)))
            .into_any_element()
    }
}

/// 一套组合：`text_sm` 标签 + 样式库的双层边框输入框 + 两个渐变描边按钮。
///
/// 输入框自己管高度与聚焦环，总高与同尺寸的渐变描边按钮齐平 (Medium 都是 34px)。
fn tool_field(field: &ToolField, palette: Palette) -> AnyElement {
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
                .child(div().flex_1().min_w(px(0.)).child(field.field.clone()))
                .child(field.browse.clone())
                .child(field.auto_button.clone()),
        )
        .into_any_element()
}

/// 导航当前项：参考 demo 的中性 accent 观感，只靠字重与文字色区分。
///
/// 不染 primary、也不铺背景：默认主题里 accent 与导航底色同值，铺了也看不出差别。
fn nav_entry(label: &'static str, palette: Palette) -> AnyElement {
    div()
        .h(px(32.))
        .w_full()
        .flex()
        .items_center()
        .px(px(12.))
        .rounded(palette.radius)
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.accent_foreground)
        .child(label)
        .into_any_element()
}
