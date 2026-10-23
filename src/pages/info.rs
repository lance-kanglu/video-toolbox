//! 信息界面：分析结果表格、表格右键菜单与表格下方的批量操作。
//!
//! 拖放落在表格区域、或点下方的「选择文件」：每个文件一个后台任务，任务里只做阻塞的
//! ffprobe / mediainfo 调用，回到前台再写表格。结果按完成顺序追加，不保证与拖入顺序
//! 一致 —— 单个文件的解析耗时相差很大。

use crate::app::{AppView, EntriesTable, display_name};
use crate::pages::{BLOCK_GAP, BLOCK_GAP_FIRST, section_desc, section_title};
use crate::probe;
use crate::theme::Palette;
use crate::tools;
use gpui_kit::component::table::{DataTable, TableEvent, TableState};
use gpui_kit::component::{h_flex, v_flex};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gpui_kit::*;
use gpui_kit_skeuomorph::GradientButton;

/// 信息页自己的控件与局部状态。
pub(crate) struct InfoPageState {
    pub(crate) info_pick: Entity<GradientButton>,
    pub(crate) copy_all: Entity<GradientButton>,
    pub(crate) clear_all: Entity<GradientButton>,
    pub(crate) undo: Entity<GradientButton>,
    /// 没有可撤销的删除时顶上的禁用版「撤销删除」。
    pub(crate) undo_disabled: Entity<GradientButton>,
    pub(crate) table: Entity<TableState<EntriesTable>>,
    pub(crate) pending: usize,
    pub(crate) scroll: ScrollHandle,
}

impl InfoPageState {
    pub(crate) fn new(
        view: WeakEntity<AppView>,
        window: &mut Window,
        cx: &mut Context<AppView>,
    ) -> (Self, Vec<Subscription>) {
        let info_pick = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("选择文件")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.pick_info_files(cx)).ok();
                    })
            })
        };
        let copy_all = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .primary()
                    .label("全部复制")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.copy_all_tags(cx)).ok();
                    })
            })
        };
        let clear_all = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("清空列表")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.clear_entries(cx)).ok();
                    })
            })
        };
        let undo = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("撤销删除")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.undo_last(cx)).ok();
                    })
            })
        };
        let undo_disabled = cx.new(|_| GradientButton::new().label("撤销删除").disabled(true));

        let column_widths = Rc::new(RefCell::new(Vec::new()));
        let table = cx.new(|cx| {
            TableState::new(
                EntriesTable::new(view.clone(), column_widths.clone()),
                window,
                cx,
            )
            .row_selectable(true)
            .col_selectable(false)
            .sortable(true)
            .col_resizable(true)
            .col_movable(false)
        });
        let mut subscriptions = Vec::new();
        {
            let widths = column_widths.clone();
            subscriptions.push(cx.subscribe(&table, move |_, _, event: &TableEvent, _| {
                if let TableEvent::ColumnWidthsChanged(changed) = event {
                    *widths.borrow_mut() = changed.clone();
                }
            }));
        }

        let state = Self {
            info_pick,
            copy_all,
            clear_all,
            undo,
            undo_disabled,
            table,
            pending: 0,
            scroll: ScrollHandle::new(),
        };
        (state, subscriptions)
    }
}

pub(crate) fn info_page(
    state: &mut InfoPageState,
    palette: Palette,
    _window: &Window,
    cx: &mut Context<AppView>,
) -> AnyElement {
    // 外层可滚动：窗口压到最小 600 × 400 时，固定内容加上表格最小高度会超出可视区，
    // 这时整页滚动；正常尺寸下内层 min_h_full 撑满，表格照旧吃掉剩余高度。
    div()
        .id("info-page")
        .size_full()
        .overflow_y_scroll()
        .track_scroll(&state.scroll)
        .child(
            v_flex()
                .w_full()
                .min_h_full()
                .px(px(16.))
                .py(px(14.))
                .gap(px(6.))
                .child(section_title("视频分析", palette))
                .child(section_desc(
                    "请将视频文件拖动到下方，或点「选择文件」，右击执行更多操作",
                    palette,
                ))
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .mt(px(BLOCK_GAP_FIRST))
                        .child(state.info_pick.clone()),
                )
                .child(
                    div()
                        .id("info-table-drop")
                        .flex_1()
                        .min_h(px(160.))
                        .w_full()
                        .mt(px(BLOCK_GAP))
                        .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                            this.handle_drop(paths, window, cx);
                        }))
                        .child(DataTable::new(&state.table).stripe(true).bordered(true)),
                )
                .child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .mt(px(BLOCK_GAP))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(8.))
                                .child(state.copy_all.clone())
                                .child(state.clear_all.clone()),
                        )
                        .child(if state.table.read(cx).delegate().can_undo() {
                            state.undo.clone()
                        } else {
                            state.undo_disabled.clone()
                        }),
                ),
        )
        .into_any_element()
}

impl AppView {
    /// 「选择文件」：文件对话框与拖放走同一条分析链路。
    pub(crate) fn pick_info_files(&mut self, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(SharedString::from("选择视频文件")),
        };
        let receiver = cx.prompt_for_paths(options);
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await {
                this.update_in(cx, |this, window, cx| {
                    this.analyze_paths(paths, window, cx);
                })
                .ok();
            }
        })
        .detach();
    }

    pub(crate) fn handle_drop(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.analyze_paths(paths.paths().to_vec(), window, cx);
    }

    /// 拖放与文件对话框的共同入口：先按扩展名筛视频，再逐文件后台分析。
    pub(crate) fn analyze_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut videos = Vec::new();
        let mut rejected = 0usize;
        for path in paths {
            if path.is_dir() || !tools::is_video_path(&path) {
                rejected += 1;
            } else {
                videos.push(path);
            }
        }

        if videos.is_empty() {
            self.set_status("仅支持视频文件，已忽略拖入的内容", cx);
            return;
        }

        let tools = self.analysis_tools();
        self.info.pending += videos.len();
        let total = self.info.pending;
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
