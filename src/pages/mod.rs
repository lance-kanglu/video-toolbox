//! 各页面的共用排版口径：标题用 `text_base`，说明小字用 `text_xs` 加弱前景色；
//! 设置页与下载页共用同一套左侧导航的外观。

pub mod download;
pub mod info;
pub mod placeholder;
pub mod settings;

use crate::app::AppView;
use crate::theme::Palette;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// 左侧导航宽度；页面主体按它扣掉自己的可用宽度。
pub(crate) const NAV_WIDTH: f32 = 208.;
/// 深色导航底色：比内容区的 #262626 再暗一档，与 demo 的侧栏一致。
pub(crate) const NAV_BG_DARK: u32 = 0x232323;

pub(crate) fn section_title(text: impl Into<SharedString>, palette: Palette) -> AnyElement {
    div()
        .text_base()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.text)
        .child(text.into())
        .into_any_element()
}

pub(crate) fn section_desc(text: impl Into<SharedString>, palette: Palette) -> AnyElement {
    div()
        .text_xs()
        .text_color(palette.muted)
        .child(text.into())
        .into_any_element()
}

/// 左侧导航外壳：标题 + 若干条目，浅色取主题灰、深色固定 `#232323`。
pub(crate) fn side_nav(
    title: &'static str,
    palette: Palette,
    dark: bool,
    entries: Vec<AnyElement>,
) -> AnyElement {
    let background: Hsla = if dark {
        rgb(NAV_BG_DARK).into()
    } else {
        palette.muted_bg
    };
    v_flex()
        .w(px(NAV_WIDTH))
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
                .child(title),
        )
        .child(
            v_flex()
                .flex_1()
                .px(px(8.))
                .pb(px(10.))
                .gap(px(2.))
                .children(entries),
        )
        .into_any_element()
}

/// 导航项：32px 高、12px 横向内边距、圆角取主题半径。
///
/// 选中铺 `accent` 底 + `accent_foreground` 文字 + MEDIUM 字重；未选中是
/// `muted_foreground`，悬停时变成与选中一致的 accent 底与前景色。
pub(crate) fn nav_entry(
    id_name: &'static str,
    index: usize,
    label: &'static str,
    palette: Palette,
    selected: bool,
    cx: &mut Context<AppView>,
    on_click: impl Fn(&mut AppView, &mut Context<AppView>) + 'static,
) -> AnyElement {
    let accent = palette.accent;
    let accent_foreground = palette.accent_foreground;
    div()
        .id((id_name, index))
        .h(px(32.))
        .w_full()
        .flex()
        .items_center()
        .px(px(12.))
        .rounded(palette.radius)
        .text_sm()
        .cursor_pointer()
        .when(selected, |this| {
            this.bg(accent)
                .text_color(accent_foreground)
                .font_weight(FontWeight::MEDIUM)
        })
        .when(!selected, |this| {
            this.text_color(palette.muted)
                .hover(move |this| this.bg(accent).text_color(accent_foreground))
        })
        .child(label)
        .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
        .into_any_element()
}
