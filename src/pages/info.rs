//! 信息界面：拖放区、详情表格与表格右键菜单的拖动入口。
//!
//! 每个文件一个后台任务：任务里只做阻塞的 ffprobe / mediainfo 调用，回到前台再写表格。
//! 结果按完成顺序追加，不保证与拖入顺序一致 —— 单个文件的解析耗时相差很大。

use crate::app::{AppView, display_name};
use crate::pages::{section_desc, section_title};
use crate::probe;
use crate::tools;
use gpui_kit::assets::IconName;
use gpui_kit::component::table::DataTable;
use gpui_kit::component::{Icon, Sizable as _, Size, v_flex};

use gpui_kit::*;

impl AppView {
    pub(crate) fn info_page(&self, _window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        // 外层可滚动：窗口压到最小 600 × 400 时，固定内容加上表格最小高度会超出可视区，
        // 这时整页滚动；正常尺寸下内层 min_h_full 撑满，表格照旧吃掉剩余高度。
        div()
            .id("info-page")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.info_scroll)
            .child(
                v_flex()
                    .w_full()
                    .min_h_full()
                    .px(px(16.))
                    .py(px(14.))
                    .gap(px(6.))
                    .child(section_title("视频分析", palette))
                    .child(section_desc(
                        "请将要分析的视频文件拖动到下方的区域中去，仅识别视频文件",
                        palette,
                    ))
                    .child(self.drop_zone(cx))
                    .child(div().mt(px(10.)).child(section_title("详情展示", palette)))
                    .child(section_desc(
                        "在具体的条目上可以右击打开菜单，执行更多操作",
                        palette,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(160.))
                            .w_full()
                            .mt(px(4.))
                            .child(DataTable::new(&self.table).stripe(true).bordered(true)),
                    ),
            )
            .into_any_element()
    }

    fn drop_zone(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let primary = palette.primary;
        div()
            .id("info-drop-zone")
            .w_full()
            .h(px(136.))
            .flex_shrink_0()
            .rounded(palette.radius_lg)
            .border_1()
            .border_dashed()
            .border_color(palette.border)
            .bg(palette.muted_bg)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(8.))
            .hover(move |style| style.border_color(primary))
            .child(
                Icon::new(IconName::Upload)
                    .with_size(Size::Large)
                    .text_color(palette.muted),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(palette.muted)
                    .child("请拖入视频文件"),
            )
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.handle_drop(paths, window, cx);
            }))
            .into_any_element()
    }

    pub(crate) fn handle_drop(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut videos = Vec::new();
        let mut rejected = 0usize;
        for path in paths.paths() {
            if path.is_dir() || !tools::is_video_path(path) {
                rejected += 1;
            } else {
                videos.push(path.clone());
            }
        }

        if videos.is_empty() {
            self.set_status("仅支持视频文件，已忽略拖入的内容", cx);
            return;
        }

        let tools = self.analysis_tools();
        self.pending += videos.len();
        let total = self.pending;
        self.set_status(format!("正在分析 {total} 个文件…"), cx);

        for path in videos {
            let tools = tools.clone();
            let name = display_name(&path);
            cx.spawn_in(window, async move |this, cx| {
                let result = cx
                    .background_spawn(async move { probe::analyze(&path, &tools) })
                    .await;
                this.update(cx, |this, cx| this.finish_analysis(name, result, cx))
                    .ok();
            })
            .detach();
        }

        if rejected > 0 {
            self.set_status(
                format!("正在分析 {total} 个文件，已忽略 {rejected} 个非视频文件"),
                cx,
            );
        }
    }
}
