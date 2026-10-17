//! 下载界面：链接与 cookies 输入、执行操作下拉菜单、进度条、总结预览与下载管理表格。
//!
//! 「执行操作」下拉菜单用样式库的自由函数版本，因为它的宽度要在渲染时按窗口宽度算，
//! 才能与左右两个输入框三等分同一行；设置页的 Whisper 三个下拉菜单同理。

use crate::app::{AppView, field_input, field_text};
use crate::download::{self, DownloadAction, DownloadRecord, JobOutcome, JobRequest, JobState, Phase};
use crate::pages::{section_desc, section_title};
use crate::theme::Palette;
use gpui_kit::base::text::{TextView, TextViewStyle};
use gpui_kit::component::Size;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::table::{Column, ColumnSort, DataTable, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit_skeuomorph::gradient_select;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 总结预览的最小高度：与内容为空时的高度一致，内容变多就跟着长高。
const SUMMARY_MIN_HEIGHT: f32 = 200.;
/// 下载管理表格的固定高度。
const TABLE_HEIGHT: f32 = 240.;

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

    pub(crate) fn push(&mut self, record: DownloadRecord) {
        self.rows.push(record);
    }

    pub(crate) fn rows(&self) -> &[DownloadRecord] {
        &self.rows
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
            PopupMenuItem::new("打开所在文件夹").on_click(move |_, _, cx| {
                cx.reveal_path(&folder);
            }),
        );

        for (label, path) in [
            ("打开视频", record.video.clone()),
            ("打开音频", record.audio.clone()),
            ("打开转写", record.transcript.clone()),
            ("打开总结", record.summary.clone()),
        ] {
            let Some(path) = path.filter(|path| path.is_file()) else {
                continue;
            };
            menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                cx.open_with_system(&path);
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
        // 三个控件等分一行：页面左右各 16px 内边距，中间两道 8px 间隙。
        let row_width = window.viewport_size().width - px(32.);
        let column_width = ((row_width - px(16.)) / 3.).max(px(120.));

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

        div()
            .id("download-page")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.download_scroll)
            .child(
                v_flex()
                    .w_full()
                    .px(px(16.))
                    .py(px(14.))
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
                            .items_center()
                            .gap(px(8.))
                            .mt(px(12.))
                            .child(self.download_start.clone())
                            .child(self.download_reset.clone()),
                    )
                    .child(
                        div()
                            .w_full()
                            .mt(px(10.))
                            .child(
                                Progress::new("download-progress")
                                    .value(self.download_progress)
                                    .loading(self.download_phase.is_indeterminate()),
                            ),
                    )
                    .child(div().mt(px(18.)).child(section_title("总结预览", palette)))
                    .child(section_desc(
                        "当前视频/音频下载完毕后，若选择了总结，可在下方预览",
                        palette,
                    ))
                    .child(self.summary_preview(palette, cx))
                    .child(div().mt(px(18.)).child(section_title("下载管理", palette)))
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
                    ),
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

    /// 按当前表单起一次下载，然后每 100 毫秒读一次共享状态。
    pub(crate) fn start_download(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.download_phase.is_busy() {
            self.set_status("已有下载任务在进行中，请等待完成", cx);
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

        let whisper_exe = if action.wants_transcript() {
            let Some(path) = self.whisper.resolved.clone() else {
                self.set_status(
                    "未找到 Whisper-Server，请先在「设置 → 外部工具」里指定路径",
                    cx,
                );
                return;
            };
            path
        } else {
            // 不转写的动作不需要 Whisper，给个占位路径即可。
            self.whisper.resolved.clone().unwrap_or_default()
        };

        let request = JobRequest {
            url,
            cookies,
            action,
            downloads_dir: self.config.downloads_dir(),
            bin_dir: self.config.bin_dir(),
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
        self.download_phase = Phase::Preparing;
        self.download_progress = 0.;
        self.download_detail = SharedString::default();
        self.set_status("开始下载…", cx);
        download::spawn_job(request, state.clone());

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let snapshot = {
                    let Ok(mut guard) = state.lock() else { break };
                    (
                        guard.phase,
                        guard.progress,
                        guard.detail.clone(),
                        guard.result.take(),
                    )
                };
                let finished = snapshot.3.is_some();
                let alive = this
                    .update(cx, |this, cx| {
                        this.apply_job_progress(snapshot.0, snapshot.1, snapshot.2, snapshot.3, cx)
                    })
                    .is_ok();
                if !alive || finished {
                    break;
                }
            }
        })
        .detach();
    }

    /// 把一次轮询到的快照写进界面；`result` 非空表示任务结束。
    pub(crate) fn apply_job_progress(
        &mut self,
        phase: Phase,
        progress: f32,
        detail: String,
        result: Option<JobOutcome>,
        cx: &mut Context<Self>,
    ) {
        let phase_changed = self.download_phase != phase;
        let detail_changed = self.download_detail.as_ref() != detail;
        let progress_changed = (self.download_progress - progress).abs() >= 0.5;
        self.download_phase = phase;
        self.download_progress = progress;
        if detail_changed {
            self.download_detail = detail.clone().into();
            if !detail.is_empty() && phase.is_busy() {
                self.status = detail.into();
            }
        }

        let had_result = result.is_some();
        if let Some(outcome) = result {
            match (&outcome.error, &outcome.record) {
                (Some(error), _) => self.status = format!("下载失败：{error}").into(),
                (None, Some(record)) => self.status = format!("已下载 {}", record.title).into(),
                (None, None) => self.status = "下载完成".into(),
            }
            if let Some(record) = outcome.record {
                self.download_table.update(cx, |table, cx| {
                    table.delegate_mut().push(record);
                    table.refresh(cx);
                    cx.notify();
                });
                self.save_downloads(cx);
            }
            if let Some(summary) = outcome.summary {
                self.download_summary = summary.into();
            }
        }
        // 每 100 毫秒一次轮询：没有实质变化就不重绘整页。
        if phase_changed || detail_changed || progress_changed || had_result {
            cx.notify();
        }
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
