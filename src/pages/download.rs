//! 下载界面：左侧「下载导航」+ 右侧三节主体 (下载视频 / 总结预览 / 下载管理)。
//!
//! 「执行操作」下拉菜单用样式库的自由函数版本，因为它的宽度要在渲染时按窗口宽度算，
//! 才能与左右两个输入框三等分同一行；设置页的 Whisper 三个下拉菜单同理。

use crate::app::{AppView, field_input, field_text};
use crate::download::{
    self, DownloadAction, DownloadRecord, JobControl, JobOutcome, JobRequest, JobState, JobTask, Phase,
};
use crate::pages::{NAV_WIDTH, nav_entry, section_desc, section_title, side_nav};
use crate::theme::Palette;
use gpui_kit::base::text::{TextView, TextViewStyle};
use gpui_kit::component::Size;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, DataTable, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit_skeuomorph::gradient_select;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 导航栏里的三节，与右侧标题一一对应。
const SECTIONS: [&str; 3] = ["下载视频", "总结预览", "下载管理"];
/// 总结预览的最小高度：与内容为空时的高度一致，内容变多就跟着长高。
const SUMMARY_MIN_HEIGHT: f32 = 200.;
/// 下载管理表格的固定高度。
const TABLE_HEIGHT: f32 = 480.;
/// 轮询共享状态的间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// 下载管理表格的委托：行数据在这里，右键菜单把动作送回外壳。
pub(crate) struct DownloadsTable {
    pub(crate) rows: Vec<DownloadRecord>,
    sort: Option<(usize, ColumnSort)>,
    view: WeakEntity<AppView>,
}

impl DownloadsTable {
    pub(crate) fn new(view: WeakEntity<AppView>) -> Self {
        Self {
            rows: Vec::new(),
            sort: None,
            view,
        }
    }

    pub(crate) fn set_rows(&mut self, rows: Vec<DownloadRecord>) {
        self.rows = rows;
    }

    pub(crate) fn rows(&self) -> &[DownloadRecord] {
        &self.rows
    }

    /// 同 id 的记录原地替换，否则追加；返回是否替换了已有行。
    pub(crate) fn upsert(&mut self, record: DownloadRecord) -> bool {
        match self.rows.iter().position(|row| row.id == record.id) {
            Some(index) => {
                self.rows[index] = record;
                true
            }
            None => {
                self.rows.push(record);
                false
            }
        }
    }

    pub(crate) fn remove(&mut self, row_ix: usize) -> Option<DownloadRecord> {
        if row_ix >= self.rows.len() {
            return None;
        }
        Some(self.rows.remove(row_ix))
    }
}

/// 某一行某一列参与排序的文字；存在性列按「存在 / 缺失」排。
fn cell_text(record: &DownloadRecord, col_ix: usize) -> String {
    match col_ix {
        0 => record.title.clone(),
        1 => record.downloaded_at.clone(),
        2 => state_text(&record.video),
        3 => state_text(&record.audio),
        4 => state_text(&record.transcript),
        _ => state_text(&record.summary),
    }
}

fn state_text(path: &Option<PathBuf>) -> String {
    if exists(path) { "存在" } else { "缺失" }.to_string()
}

fn exists(path: &Option<PathBuf>) -> bool {
    path.as_ref().is_some_and(|path| path.is_file())
}

impl TableDelegate for DownloadsTable {
    fn columns_count(&self, _: &App) -> usize {
        6
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let column = match col_ix {
            0 => Column::new("title", "视频标题").width(px(300.)),
            1 => Column::new("downloaded_at", "下载时间").width(px(150.)),
            2 => Column::new("video", "视频").width(px(76.)),
            3 => Column::new("audio", "音频").width(px(76.)),
            4 => Column::new("transcript", "转写").width(px(76.)),
            _ => Column::new("summary", "总结").width(px(76.)),
        };
        let column = column.resizable(true).movable(false).sortable();
        match self.sort {
            Some((active_col, sort)) if active_col == col_ix => column.sort(sort),
            _ => column,
        }
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) {
        self.sort = match sort {
            ColumnSort::Default => None,
            _ => Some((col_ix, sort)),
        };
        match sort {
            ColumnSort::Ascending => self.rows.sort_by_key(|row| cell_text(row, col_ix)),
            ColumnSort::Descending => self
                .rows
                .sort_by_key(|row| std::cmp::Reverse(cell_text(row, col_ix))),
            // 恢复默认顺序 = 按插入顺序，也就是下载完成的先后。
            ColumnSort::Default => self.rows.sort_by_key(|record| record.id),
        }
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(record) = self.rows.get(row_ix) else {
            return div().into_any_element();
        };
        if col_ix < 2 {
            return div()
                .truncate()
                .child(cell_text(record, col_ix))
                .into_any_element();
        }

        let present = exists(match col_ix {
            2 => &record.video,
            3 => &record.audio,
            4 => &record.transcript,
            _ => &record.summary,
        });
        // 存在用成功语义色，缺失用警告语义色。
        let theme = cx.theme();
        let color = if present { theme.success } else { theme.warning };
        div()
            .text_color(color)
            .child(if present { "存在" } else { "缺失" })
            .into_any_element()
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(record) = self.rows.get(row_ix).cloned() else {
            return menu;
        };
        let view = self.view.clone();
        let danger = cx.theme().danger;
        let folder = record.folder.clone();
        let mut menu = menu.item(
            PopupMenuItem::new("打开文件夹").on_click(move |_, _, cx| {
                cx.reveal_path(&folder);
            }),
        );

        // 总结已经生成：可以直接把它的 .md 渲染到上面的预览区。
        if exists(&record.summary) {
            let view = view.clone();
            menu = menu.item(PopupMenuItem::new("预览总结").on_click(move |_, _, cx| {
                view.update(cx, |this, cx| this.preview_summary(row_ix, cx))
                    .ok();
            }));
        }
        // 缺什么补什么：转写缺失可以重跑转写，总结缺失可以重跑总结。
        if !exists(&record.transcript) {
            let view = view.clone();
            menu = menu.item(PopupMenuItem::new("重新转写").on_click(move |_, _, cx| {
                view.update(cx, |this, cx| this.retranscribe(row_ix, cx))
                    .ok();
            }));
        }
        if !exists(&record.summary) {
            let view = view.clone();
            menu = menu.item(PopupMenuItem::new("重新总结").on_click(move |_, _, cx| {
                view.update(cx, |this, cx| this.resummarize(row_ix, cx))
                    .ok();
            }));
        }

        menu.item(
            PopupMenuItem::element(move |_, _| div().text_color(danger).child("移除记录"))
                .on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| this.remove_download(row_ix, cx))
                        .ok();
                }),
        )
    }
}

/// 一等分的输入列：标签在上，控件在下。
fn labeled_column(label: &'static str, palette: Palette, control: AnyElement) -> AnyElement {
    v_flex()
        .flex_1()
        .min_w(px(0.))
        .gap(px(4.))
        .child(div().text_sm().text_color(palette.text).child(label))
        .child(control)
        .into_any_element()
}

impl AppView {
    pub(crate) fn download_page(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let busy = self.download_phase.is_busy();
        // 三个控件等分一行：内容区扣掉导航与左右留白，再扣两道 8px 间隙。
        let content_width = window.viewport_size().width - px(NAV_WIDTH) - px(20.) - px(16.);
        let column_width = ((content_width - px(16.)) / 3.).max(px(120.));

        let action = gradient_select(
            &self.download_buttons,
            &self.download_selects,
            download::ACTION_KEY,
            &DownloadAction::LABELS,
            "选择操作",
            column_width,
            Size::Medium,
            busy,
            cx,
        );

        h_flex()
            .size_full()
            .child(self.download_nav(cx))
            .child(
                v_flex()
                    .id("download-page")
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.download_scroll)
                    .pl(px(20.))
                    .pr(px(16.))
                    .py(px(14.))
                    .gap(px(6.))
                    // 每节都是滚动容器的直接子元素：scroll_to_top_of_item 才能按下标定位。
                    .child(self.form_section(palette, action))
                    .child(self.summary_section(palette, cx))
                    .child(self.manage_section(palette)),
            )
            .into_any_element()
    }

    fn download_nav(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let mut entries = Vec::new();
        for (index, title) in SECTIONS.into_iter().enumerate() {
            entries.push(nav_entry(
                "download-nav",
                index,
                title,
                palette,
                index == self.download_section,
                cx,
                move |this, cx| this.select_download_section(index, cx),
            ));
        }
        side_nav("下载导航", palette, self.mode.is_dark(), entries)
    }

    /// 第一节：链接、cookies、执行操作、按钮与进度条。
    fn form_section(&self, palette: Palette, action: AnyElement) -> AnyElement {
        let progress = if self.download_progress_visible {
            div()
                .w_full()
                .mt(px(10.))
                .child(self.download_progress.clone())
                .into_any_element()
        } else {
            div().into_any_element()
        };

        v_flex()
            .w_full()
            .gap(px(6.))
            .child(section_title("下载视频", palette))
            .child(section_desc(
                "请填写视频地址，支持 B 站与 YouTube 等平台的链接，YouTube 平台还需要额外提供 cookies.txt",
                palette,
            ))
            .child(
                h_flex()
                    .w_full()
                    .items_end()
                    .gap(px(8.))
                    .mt(px(12.))
                    .child(labeled_column(
                        "视频链接",
                        palette,
                        self.download_url.clone().into_any_element(),
                    ))
                    .child(labeled_column(
                        "cookies.txt 路径",
                        palette,
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .child(self.download_cookies.clone()),
                            )
                            .child(self.download_cookies_browse.clone())
                            .into_any_element(),
                    ))
                    .child(labeled_column("执行操作", palette, action)),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .mt(px(12.))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.))
                            .child(self.download_start.clone())
                            .child(self.download_reset.clone()),
                    )
                    .child(self.download_terminate.clone()),
            )
            .child(progress)
            .into_any_element()
    }

    /// 第二节：总结预览。
    fn summary_section(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(section_title("总结预览", palette))
            .child(section_desc(
                "当前视频/音频下载完毕后，若选择了总结，可在下方预览",
                palette,
            ))
            .child(self.summary_preview(palette, cx))
            .into_any_element()
    }

    /// 第三节：下载管理表格。
    fn manage_section(&self, palette: Palette) -> AnyElement {
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(section_title("下载管理", palette))
            .child(section_desc(
                "已下载的记录可以在下面进行管理，右击执行操作",
                palette,
            ))
            .child(
                div()
                    .w_full()
                    .h(px(TABLE_HEIGHT))
                    .mt(px(6.))
                    .child(DataTable::new(&self.download_table).stripe(true).bordered(true)),
            )
            .into_any_element()
    }

    /// 总结预览：高度随内容长高，最矮与空态一致。
    fn summary_preview(&self, palette: Palette, cx: &mut Context<Self>) -> AnyElement {
        let markdown = summary_body(&self.download_summary);
        let empty = markdown.is_empty();
        div()
            .w_full()
            .min_h(px(SUMMARY_MIN_HEIGHT))
            .mt(px(6.))
            .rounded(palette.radius)
            .border_1()
            .border_color(palette.border)
            .overflow_hidden()
            .when(empty, |this| {
                this.h(px(SUMMARY_MIN_HEIGHT))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_sm()
                            .text_color(palette.muted)
                            .child("尚未生成总结"),
                    )
            })
            .when(!empty, |this| this.child(summary_text_view(markdown, cx)))
            .into_any_element()
    }

    /// 点导航项：记住选中项，并把右栏滚到对应一节的首部。
    pub(crate) fn select_download_section(&mut self, index: usize, cx: &mut Context<Self>) {
        self.download_section = index;
        self.download_scroll.scroll_to_top_of_item(index);
        cx.notify();
    }

    /// 按当前表单起一次下载。
    pub(crate) fn start_download(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.download_progress_visible {
            self.set_status("已有任务在进行中，请等待完成或点「终止」", cx);
            return;
        }

        let url = field_text(&self.download_url, cx).trim().to_string();
        if url.is_empty() {
            self.set_status("请先填写视频链接", cx);
            return;
        }

        let cookies_text = field_text(&self.download_cookies, cx).trim().to_string();
        let cookies = if cookies_text.is_empty() {
            None
        } else {
            let path = PathBuf::from(&cookies_text);
            if !path.is_file() {
                self.set_status(format!("cookies.txt 不存在：{cookies_text}"), cx);
                return;
            }
            Some(path)
        };

        let action = DownloadAction::from_index(
            self.download_selects
                .read(cx)
                .selected(download::ACTION_KEY)
                .unwrap_or(DownloadAction::DEFAULT_INDEX),
        );

        self.start_job(JobTask::Download { url, cookies, action }, "下载", cx);
    }

    /// 起一个任务并开始轮询；`task` 决定这次要做哪几步。
    fn start_job(&mut self, task: JobTask, label: &'static str, cx: &mut Context<Self>) {
        // 需要转写时才有必要要求 Whisper；只总结已有转写时不需要。
        let needs_whisper = match &task {
            JobTask::Download { action, .. } => action.wants_transcript(),
            JobTask::Retranscribe { .. } => true,
            JobTask::Resummarize { record } => !exists(&record.transcript),
        };
        let whisper_exe = if needs_whisper {
            let Some(path) = self.whisper.resolved.clone() else {
                self.set_status(
                    "未找到 Whisper-Server，请先在「设置 → 外部工具」里指定路径",
                    cx,
                );
                return;
            };
            path
        } else {
            self.whisper.resolved.clone().unwrap_or_default()
        };

        let request = JobRequest {
            task,
            downloads_dir: self.config.downloads_dir(),
            bin_dir: self.config.bin_dir(),
            ffmpeg: self.ffmpeg.resolved.clone(),
            ytdlp: self.ytdlp.resolved.clone(),
            whisper_exe,
            whisper: self.config.whisper.clone(),
            ai: self.config.ai.clone(),
            whisper_service: self.whisper_service.clone(),
        };
        let state: Arc<Mutex<JobState>> = Arc::new(Mutex::new(JobState {
            phase: Phase::Preparing,
            detail: "正在准备…".to_string(),
            ..Default::default()
        }));
        let control = Arc::new(JobControl::new());

        // 任务号自增：旧任务即使还在收尾，它的轮询也会因为对不上号而退出。
        self.download_job_counter += 1;
        let job_id = self.download_job_counter;
        self.download_job = Some(job_id);
        self.download_control = Some(control.clone());
        self.download_cancelled = false;
        self.download_progress_visible = true;
        self.download_phase = Phase::Preparing;
        self.download_task = label;
        self.download_detail = SharedString::default();
        self.download_progress.update(cx, |bar, cx| {
            bar.set_value(0., cx);
            bar.set_loading(false, cx);
        });
        self.set_status(format!("开始{label}…"), cx);
        download::spawn_job(request, state.clone(), control);

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let snapshot = {
                    let Ok(mut guard) = state.lock() else { break };
                    (
                        guard.phase,
                        guard.progress,
                        guard.detail.clone(),
                        guard.result.take(),
                    )
                };
                let keep_going = this
                    .update(cx, |this, cx| {
                        this.apply_job_progress(
                            job_id,
                            snapshot.0,
                            snapshot.1,
                            snapshot.2,
                            snapshot.3,
                            cx,
                        )
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
            }
        })
        .detach();
    }

    /// 把一次轮询到的快照写进界面；返回是否继续轮询。
    fn apply_job_progress(
        &mut self,
        job_id: u64,
        phase: Phase,
        progress: f32,
        detail: String,
        result: Option<JobOutcome>,
        cx: &mut Context<Self>,
    ) -> bool {
        // 已被新任务取代：这一轮之后不再更新界面。
        if self.download_job != Some(job_id) {
            return false;
        }

        // 点了「终止」：阶段与进度都不再采纳，只收下可能已经落盘的部分记录。
        if self.download_cancelled {
            if let Some(outcome) = result {
                self.absorb_outcome(outcome, cx);
                self.finish_job(cx);
            }
            return false;
        }

        self.download_phase = phase;
        self.download_progress.update(cx, |bar, cx| {
            bar.set_value(progress, cx);
            bar.set_loading(phase.is_indeterminate(), cx);
        });
        if self.download_detail.as_ref() != detail {
            self.download_detail = detail.clone().into();
            if !detail.is_empty() && phase.is_busy() {
                self.status = detail.into();
            }
        }

        if let Some(outcome) = result {
            self.absorb_outcome(outcome, cx);
            self.finish_job(cx);
            return false;
        }
        true
    }

    /// 收下任务产出：记录、总结预览、状态栏文案。
    fn absorb_outcome(&mut self, outcome: JobOutcome, cx: &mut Context<Self>) {
        if let Some(record) = outcome.record {
            self.download_table.update(cx, |table, cx| {
                table.delegate_mut().upsert(record);
                table.refresh(cx);
                cx.notify();
            });
            self.save_downloads(cx);
        }
        if let Some(summary) = outcome.summary {
            self.download_summary = summary.into();
        }

        if outcome.cancelled {
            return;
        }
        let label = self.download_task;
        match outcome.error {
            Some(error) => self.status = format!("{label}失败：{error}").into(),
            None => self.status = format!("{label}完成").into(),
        }
    }

    /// 收尾：进度条消失、任务号清空。
    fn finish_job(&mut self, cx: &mut Context<Self>) {
        self.download_job = None;
        self.download_control = None;
        self.download_cancelled = false;
        self.download_progress_visible = false;
        self.download_phase = Phase::Idle;
        self.download_progress.update(cx, |bar, cx| {
            bar.set_loading(false, cx);
            bar.set_value(0., cx);
        });
        cx.notify();
    }

    /// 终止当前任务：进度条立即消失，后台线程在下一个检查点收尾。
    pub(crate) fn terminate_download(&mut self, cx: &mut Context<Self>) {
        if !self.download_progress_visible {
            self.set_status("当前没有正在进行的任务", cx);
            return;
        }
        if let Some(control) = &self.download_control {
            control.cancel();
        }
        self.download_cancelled = true;
        self.download_progress_visible = false;
        self.download_phase = Phase::Idle;
        self.download_detail = SharedString::default();
        self.set_status("已终止当前任务", cx);
    }

    /// 重置：两个输入框清空，执行操作回到默认项。
    pub(crate) fn reset_download_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = field_input(&self.download_url, cx);
        url.update(cx, |state, cx| state.set_value(String::new(), window, cx));
        let cookies = field_input(&self.download_cookies, cx);
        cookies.update(cx, |state, cx| state.set_value(String::new(), window, cx));
        self.download_selects.update(cx, |state, cx| {
            state.set_selected(download::ACTION_KEY, DownloadAction::DEFAULT_INDEX);
            cx.notify();
        });
        self.set_status("已重置下载表单", cx);
    }

    /// 选一个 cookies.txt 并写进输入框。
    pub(crate) fn browse_cookies(&mut self, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from("选择 cookies.txt")),
        };
        let receiver = cx.prompt_for_paths(options);
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(path) = paths.into_iter().next()
            {
                let text = path.display().to_string();
                this.update_in(cx, |this, window, cx| {
                    let input = field_input(&this.download_cookies, cx);
                    input.update(cx, |state, cx| state.set_value(text.clone(), window, cx));
                    this.set_status(format!("cookies.txt 已设为 {text}"), cx);
                })
                .ok();
            }
        })
        .detach();
    }

    /// 把已存在的总结文件读出来渲染到预览区。
    pub(crate) fn preview_summary(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let path = self
            .download_table
            .read(cx)
            .delegate()
            .rows()
            .get(row_ix)
            .and_then(|record| record.summary.clone());
        let Some(path) = path else {
            return;
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => {
                self.download_summary = text.into();
                self.select_download_section(1, cx);
                self.set_status(format!("已载入 {}", path.display()), cx);
            }
            Err(error) => self.set_status(format!("读取总结失败：{error}"), cx),
        }
    }

    /// 补做转写：只跑 Whisper，写完 transcript.txt 后更新记录。
    pub(crate) fn retranscribe(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let record = self.record_at(row_ix, cx);
        let Some(record) = record else {
            return;
        };
        self.start_job(JobTask::Retranscribe { record }, "转写", cx);
    }

    /// 补做总结：有转写就直接总结，没有就先补转写。
    pub(crate) fn resummarize(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let record = self.record_at(row_ix, cx);
        let Some(record) = record else {
            return;
        };
        self.start_job(JobTask::Resummarize { record }, "总结", cx);
    }

    fn record_at(&self, row_ix: usize, cx: &App) -> Option<DownloadRecord> {
        self.download_table
            .read(cx)
            .delegate()
            .rows()
            .get(row_ix)
            .cloned()
    }

    /// 只移除记录，磁盘上的文件原样保留。
    pub(crate) fn remove_download(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let removed = self.download_table.update(cx, |table, cx| {
            let removed = table.delegate_mut().remove(row_ix);
            table.refresh(cx);
            cx.notify();
            removed
        });
        if let Some(record) = removed {
            self.save_downloads(cx);
            self.set_status(format!("已移除记录 {}", record.title), cx);
        }
    }

    fn save_downloads(&self, cx: &App) {
        let records = self.download_table.read(cx).delegate().rows().to_vec();
        download::save_records(&self.config.downloads_index(), &records);
    }
}

/// 渲染总结前丢掉 Markdown 的第一行 (通常是模型给的一级标题)。
fn summary_body(text: &str) -> String {
    match text.split_once('\n') {
        Some((_, rest)) => rest.trim_start_matches(['\r', '\n']).to_string(),
        None => String::new(),
    }
}

/// 总结的 Markdown 视图：正文 text_sm，二级标题 text_base，三级及之后 text_sm。
fn summary_text_view(markdown: String, cx: &mut Context<AppView>) -> AnyElement {
    let theme = gpui_kit::base::Theme::global(cx);
    let style = TextViewStyle::from_theme(&theme).with_heading(|level| {
        let size = if level == 2 { rems(1.0) } else { rems(0.875) };
        StyleRefinement::default().text_size(size)
    });
    TextView::markdown("summary-preview", SharedString::from(markdown))
        .style(style)
        .selectable(true)
        .text_sm()
        .p(px(12.))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::summary_body;

    #[test]
    fn the_first_line_is_dropped_before_rendering() {
        assert_eq!(summary_body("## 标题\n\n正文"), "正文");
        assert_eq!(summary_body("## 标题\n- 一\n- 二"), "- 一\n- 二");
        assert_eq!(summary_body("只有一行"), "");
        assert_eq!(summary_body(""), "");
    }
}
