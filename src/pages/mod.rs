//! 各页面的共用排版口径：标题用 `text_base`，说明小字用 `text_xs` 加弱前景色。

pub mod download;
pub mod info;
pub mod placeholder;
pub mod settings;

use crate::theme::Palette;
use gpui_kit::*;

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
