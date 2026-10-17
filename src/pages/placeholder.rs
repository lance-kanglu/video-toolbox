//! 下载与转换界面：先留空，只放页面标题与一句说明。

use crate::app::AppView;
use crate::pages::{section_desc, section_title};
use gpui_kit::component::v_flex;
use gpui_kit::*;

impl AppView {
    pub(crate) fn placeholder_page(&self, title: &'static str) -> AnyElement {
        let palette = self.palette;
        v_flex()
            .size_full()
            .px(px(16.))
            .py(px(14.))
            .gap(px(6.))
            .child(section_title(title, palette))
            .child(section_desc("该界面尚未实现", palette))
            .into_any_element()
    }
}
