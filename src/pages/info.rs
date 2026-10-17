//! 信息界面：分析结果表格、表格右键菜单与表格下方的批量操作。
//!
//! 拖放直接落在表格区域上：每个文件一个后台任务，任务里只做阻塞的 ffprobe / mediainfo
//! 调用，回到前台再写表格。结果按完成顺序追加，不保证与拖入顺序一致 —— 单个文件的解析
//! 耗时相差很大。

use crate::app::{AppView, display_name};
use crate::pages::{section_desc, section_title};
use crate::probe;
use crate::tools;
use gpui_kit::component::table::DataTable;
use gpui_kit::component::{h_flex, v_flex};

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
                        "请将视频文件拖动到下方进行分析，可在结果上右击，执行更多操作",
                        palette,
                    ))
                    .child(
                        div()
                            .id("info-table-drop")
                            .flex_1()
                            .min_h(px(160.))
                            .w_full()
                            .mt(px(4.))
                            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                                this.handle_drop(paths, window, cx);
                            }))
                            .child(DataTable::new(&self.table).stripe(true).bordered(true)),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .mt(px(4.))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(self.copy_all.clone())
                                    .child(self.clear_all.clone()),
                            )
                            .child(self.undo.clone()),
                    ),
            )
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
