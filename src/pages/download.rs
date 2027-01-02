//! 下载界面：左侧「下载导航」+ 右侧三节主体 (下载视频 / 总结预览 / 下载管理)。
//!
//! 「执行操作 / 画质」下拉菜单是逐实例组件，宽度在渲染前按窗口三等分同步进去。
//! 导航、右栏滚动容器与每一节的骨架都与设置页共用 `pages` 里的同一套构件。

use crate::app::{AppView, cleanable_text_field, field_input, field_text, text_field};
use crate::config::Config;
use crate::download::{
    self, DownloadAction, DownloadQuality, DownloadRecord, JobControl, JobOutcome, JobRequest,
    JobSession, JobState, JobTask, Phase, PollAction, SubtitleChoice, SubtitleDetectRequest,
    SubtitleDetection, SubtitleMode,
};
use crate::pages::{
    BLOCK_GAP, BLOCK_GAP_FIRST, ButtonPair, Nav, SectionScroll, Undo, UndoStack,
    equal_column_width, field_column, page_body, page_nav, section, spawn_progress_loop,
    track_column_widths,
};
use crate::session::{LockExt as _, ProgressSignal};
use crate::theme::Palette;
use gpui_kit::base::text::{TextView, TextViewStyle};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, DataTable, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, ThemeMode, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit_skeuomorph::{DoubleBorderInput, GradientButton, GradientSelect, ThemeProgress};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// 导航条目与右栏三节一一对应，文案是同一套说法。
const NAV: Nav = Nav::new(
    "download-nav",
    "下载导航",
    &["下载视频", "总结预览", "下载管理"],
);
/// 总结预览的最小高度：与内容为空时的高度一致，内容变多就跟着长高。
const SUMMARY_MIN_HEIGHT: f32 = 200.;
/// 下载管理表格的固定高度。
const TABLE_HEIGHT: f32 = 480.;
/// 在线字幕选择弹窗卡片的宽度。
const SUBTITLE_DIALOG_WIDTH: f32 = 440.;
/// 弹窗里视频名最多展示的行数。
const SUBTITLE_TITLE_MAX_LINES: usize = 3;
/// 弹窗视频名的字号，与渲染处的 `.text_sm()` 一致 (0.875rem)。
const SUBTITLE_TITLE_FONT_SIZE_REMS: f32 = 0.875;
/// 视频名的换行测量宽度：卡片 440px 减去两侧 20px 内边距与两条 1px 描边，再留
/// 2px 余量。测量按字符宽度累加、不含字距，量出来只会偏宽，宁可提前折行，
/// 也不能给出实际渲染装不下的三行。
const SUBTITLE_TITLE_WRAP_WIDTH: f32 = SUBTITLE_DIALOG_WIDTH - 44.;
/// 记录写盘的串行化与版本号：后台任务只让最后一次请求真正落盘。
static RECORD_SAVE_LOCK: Mutex<()> = Mutex::new(());
static RECORD_SAVE_GENERATION: AtomicU64 = AtomicU64::new(0);
/// 下载管理表格的委托：行数据在这里，右键菜单把动作送回外壳。
pub(crate) struct DownloadsTable {
    pub(crate) rows: Vec<DownloadRecord>,
    sort: Option<(usize, ColumnSort)>,
    view: WeakEntity<AppView>,
    undo: UndoStack<(usize, DownloadRecord), Vec<DownloadRecord>>,
    /// 用户拖出来的列宽；刷新重建列定义时写回，免得每次下载完成都弹回默认。
    widths: Rc<RefCell<Vec<Pixels>>>,
}

impl DownloadsTable {
    pub(crate) fn new(view: WeakEntity<AppView>, widths: Rc<RefCell<Vec<Pixels>>>) -> Self {
        Self {
            rows: Vec::new(),
            sort: None,
            view,
            undo: UndoStack::default(),
            widths,
        }
    }

    pub(crate) fn set_rows(&mut self, mut rows: Vec<DownloadRecord>) {
        for record in &mut rows {
            record.refresh_presence();
        }
        self.rows = rows;
        self.undo.clear();
    }

    pub(crate) fn rows(&self) -> &[DownloadRecord] {
        &self.rows
    }

    /// 同 id 的记录原地替换，否则追加；返回是否替换了已有行。
    ///
    /// 插入 / 替换后按当前排序列重排：否则新记录悬在表尾，而列头仍显示排序图标。
    pub(crate) fn upsert(&mut self, mut record: DownloadRecord) -> bool {
        record.refresh_presence();
        let replaced = match self.rows.iter().position(|row| row.id == record.id) {
            Some(index) => {
                self.rows[index] = record;
                true
            }
            None => {
                self.rows.push(record);
                false
            }
        };
        self.apply_sort();
        replaced
    }

    pub(crate) fn remove(&mut self, row_ix: usize) -> Option<DownloadRecord> {
        if row_ix >= self.rows.len() {
            return None;
        }
        let record = self.rows.remove(row_ix);
        self.undo.push_delete((row_ix, record.clone()));
        Some(record)
    }

    /// 清空下载列表并记一个撤销点；返回移除的记录数。
    pub(crate) fn clear(&mut self) -> usize {
        let count = self.rows.len();
        if count == 0 {
            return 0;
        }
        let rows = std::mem::take(&mut self.rows);
        self.undo.push_clear(rows);
        count
    }

    /// 现在有没有可撤销的删除或清空；没有时「撤销删除」显示禁用态。
    pub(crate) fn can_undo(&self) -> bool {
        self.undo.can_undo()
    }

    /// 撤销最近一次删除或清空；返回给状态栏的一句话。
    pub(crate) fn undo(&mut self) -> Option<String> {
        match self.undo.pop()? {
            Undo::Delete((index, record)) => {
                let title = record.title.clone();
                let at = index.min(self.rows.len());
                self.rows.insert(at, record);
                self.apply_sort();
                Some(format!("已撤销删除 {title}"))
            }
            Undo::Clear(rows) => {
                let existing: std::collections::HashSet<u64> =
                    self.rows.iter().map(|row| row.id).collect();
                let mut restored: Vec<DownloadRecord> = rows
                    .into_iter()
                    .filter(|row| !existing.contains(&row.id))
                    .collect();
                let count = restored.len();
                // 先放回清空前的旧记录，再保留清空后新增的记录。
                restored.append(&mut self.rows);
                self.rows = restored;
                self.apply_sort();
                Some(format!("已撤销清空，恢复 {count} 条记录"))
            }
        }
    }

    /// 按当前排序列重排；没有排序时保持插入位置。
    fn apply_sort(&mut self) {
        let Some((col_ix, sort)) = self.sort else {
            return;
        };
        match sort {
            ColumnSort::Ascending => self.rows.sort_by_key(|row| cell_text(row, col_ix)),
            ColumnSort::Descending => self
                .rows
                .sort_by_key(|row| std::cmp::Reverse(cell_text(row, col_ix))),
            ColumnSort::Default => self.rows.sort_by_key(|record| record.id),
        }
    }
}

/// 某一行某一列参与排序的文字；存在性列读记录里的缓存，不再逐格 stat。
fn cell_text(record: &DownloadRecord, col_ix: usize) -> String {
    match col_ix {
        0 => record.title.clone(),
        1 => record.downloaded_at.clone(),
        2..=5 => state_text(record.present[col_ix - 2]).to_string(),
        _ => "缺失".to_string(),
    }
}

fn state_text(present: bool) -> &'static str {
    if present { "存在" } else { "缺失" }
}

fn exists(path: &Option<PathBuf>) -> bool {
    path.as_ref().is_some_and(|path| path.is_file())
}

/// 右键菜单里「补做某一步」的动作：磁盘上缺哪个文件才出现哪个。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RecordFix {
    RedownloadVideo,
    RedownloadAudio,
    Retranscribe,
    Resummarize,
}

impl RecordFix {
    fn label(self) -> &'static str {
        match self {
            RecordFix::RedownloadVideo => "重新下载视频",
            RecordFix::RedownloadAudio => "重新下载音频",
            RecordFix::Retranscribe => "重新转写",
            RecordFix::Resummarize => "重新总结",
        }
    }
}

/// 这条记录现在还能补哪些步骤，顺序与菜单一致。
fn record_fixes(record: &DownloadRecord) -> Vec<RecordFix> {
    let mut fixes = Vec::new();
    if !exists(&record.video) {
        fixes.push(RecordFix::RedownloadVideo);
    }
    if !exists(&record.audio) {
        fixes.push(RecordFix::RedownloadAudio);
    }
    if !exists(&record.transcript) {
        fixes.push(RecordFix::Retranscribe);
    }
    if !exists(&record.summary) {
        fixes.push(RecordFix::Resummarize);
    }
    fixes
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
        // 用户拖过列宽就以拖出来的为准；表格刷新会重建列定义，不写回来宽度就会弹回默认。
        let column = match self.widths.borrow().get(col_ix).copied() {
            Some(width) => column.width(width),
            None => column,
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
        // 恢复默认顺序 = 按插入顺序，也就是下载完成的先后。
        self.apply_sort();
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

        let present = record.present[col_ix - 2];
        // 存在用成功语义色，缺失用警告语义色。
        let theme = cx.theme();
        let color = if present {
            theme.success
        } else {
            theme.warning
        };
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
        let url = record.url.clone();
        // 菜单弹出后表格可能已经排序 / 增删：动作一律按记录 id 重新定位这一行。
        let id = record.id;
        // 链接排在最上面：它是这条记录的来源，比打开目录更接近用户的下一步。
        let mut menu = menu
            .item(PopupMenuItem::new("打开链接").on_click(move |_, _, cx| {
                // 交给系统默认浏览器；空链接由平台层直接忽略。
                cx.open_url(&url);
            }))
            .item(PopupMenuItem::new("打开目录").on_click(move |_, _, cx| {
                cx.reveal_path(&folder);
            }));

        // 总结已经生成：可以直接把它的 .md 渲染到上面的预览区。
        if exists(&record.summary) {
            let view = view.clone();
            menu = menu.item(PopupMenuItem::new("预览总结").on_click(move |_, _, cx| {
                view.update(cx, |this, cx| {
                    if let Some(row_ix) = this.download_row_of(id, cx) {
                        this.preview_summary(row_ix, cx);
                    }
                })
                .ok();
            }));
        }
        // 缺什么补什么：视频、音频、转写、总结各有一个补做入口。
        for fix in record_fixes(&record) {
            let view = view.clone();
            menu = menu.item(PopupMenuItem::new(fix.label()).on_click(move |_, _, cx| {
                view.update(cx, |this, cx| {
                    if let Some(row_ix) = this.download_row_of(id, cx) {
                        this.apply_record_fix(row_ix, fix, cx);
                    }
                })
                .ok();
            }));
        }

        // 删除项单独隔开，避免和上面的普通操作挨在一起被误点。
        menu.separator().item(
            PopupMenuItem::element(move |_, _| div().text_color(danger).child("删除记录"))
                .on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| {
                        if let Some(row_ix) = this.download_row_of(id, cx) {
                            this.remove_download(row_ix, cx);
                        }
                    })
                    .ok();
                }),
        )
    }
}

#[derive(Clone)]
struct SelectedSubtitle {
    url: String,
    cookies: String,
    choice: SubtitleChoice,
}

/// 下载页自己的控件、任务状态与滚动位置。
pub(crate) struct DownloadPageState {
    pub(crate) url: Entity<DoubleBorderInput>,
    pub(crate) cookies: Entity<DoubleBorderInput>,
    pub(crate) cookies_browse: Entity<GradientButton>,
    pub(crate) paste: Entity<GradientButton>,
    pub(crate) action: Entity<GradientSelect>,
    pub(crate) quality: Entity<GradientSelect>,
    pub(crate) subtitle_mode: Entity<GradientSelect>,
    subtitle_select: Entity<GradientSelect>,
    subtitle_cancel: Entity<GradientButton>,
    subtitle_confirm: Entity<GradientButton>,
    pub(crate) start: ButtonPair,
    pub(crate) reset: Entity<GradientButton>,
    pub(crate) terminate: ButtonPair,
    pub(crate) table: Entity<TableState<DownloadsTable>>,
    pub(crate) clear_all: Entity<GradientButton>,
    pub(crate) undo: ButtonPair,
    pub(crate) sections: SectionScroll,
    pub(crate) phase: Phase,
    pub(crate) progress: Entity<ThemeProgress>,
    pub(crate) progress_visible: bool,
    pub(crate) session: JobSession,
    pub(crate) control: Option<Arc<JobControl>>,
    pub(crate) task: &'static str,
    pub(crate) detail: SharedString,
    pub(crate) summary: SharedString,
    subtitle_detecting: bool,
    subtitle_detect_generation: u64,
    subtitle_detected_title: String,
    subtitle_detected_choices: Vec<SubtitleChoice>,
    subtitle_detected_key: Option<(String, String)>,
    selected_subtitle: Option<SelectedSubtitle>,
    subtitle_dialog_open: bool,
    start_after_subtitle_choice: bool,
}

impl DownloadPageState {
    pub(crate) fn new(
        view: WeakEntity<AppView>,
        config: &Config,
        window: &mut Window,
        cx: &mut Context<AppView>,
    ) -> Self {
        let width = equal_column_width(window, true, 3, 8.);
        let action = cx.new(|_| {
            GradientSelect::new(width, DownloadAction::LABELS)
                .selected(DownloadAction::DEFAULT_INDEX)
        });
        let quality = cx.new(|_| GradientSelect::new(width, DownloadQuality::LABELS).selected(0));
        let subtitle_mode = {
            let view = view.clone();
            cx.new(|_| {
                GradientSelect::new(width, SubtitleMode::LABELS)
                    .selected(SubtitleMode::DEFAULT_INDEX)
                    .on_select(move |index, _, cx| {
                        view.update(cx, |this, cx| this.subtitle_mode_selected(index, cx))
                            .ok();
                    })
            })
        };
        let subtitle_select = cx.new(|_| {
            GradientSelect::new(px(400.), Vec::<String>::new()).placeholder("请选择在线字幕")
        });
        let subtitle_cancel = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("取消")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.cancel_subtitle_choice(cx))
                            .ok();
                    })
            })
        };
        let subtitle_confirm = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .primary()
                    .label("确定")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.confirm_subtitle_choice(cx))
                            .ok();
                    })
            })
        };
        let url = cleanable_text_field(cx, window, "", "例如 https://www.bilibili.com/video/BV...");
        let cookies = text_field(cx, window, "", "可留空", false);
        let cookies_browse = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("浏览")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.browse_cookies(cx)).ok();
                    })
            })
        };
        let paste = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("粘贴")
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| this.paste_link(window, cx)).ok();
                    })
            })
        };
        let start = ButtonPair::new(cx, {
            let view = view.clone();
            move || {
                let view = view.clone();
                GradientButton::new()
                    .primary()
                    .label("开始")
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| this.start_download(window, cx))
                            .ok();
                    })
            }
        });
        let reset = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("重置")
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| this.reset_download_form(window, cx))
                            .ok();
                    })
            })
        };
        let terminate = ButtonPair::new(cx, {
            let view = view.clone();
            move || {
                let view = view.clone();
                GradientButton::new()
                    .label("终止")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.terminate_download(cx)).ok();
                    })
            }
        });
        let progress = cx.new(|_| ThemeProgress::new());
        let clear_all = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("清空列表")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.clear_downloads(cx)).ok();
                    })
            })
        };
        let undo = ButtonPair::new(cx, {
            let view = view.clone();
            move || {
                let view = view.clone();
                GradientButton::new()
                    .label("撤销删除")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.undo_download(cx)).ok();
                    })
            }
        });
        let column_widths = Rc::new(RefCell::new(Vec::new()));
        let table = cx.new(|cx| {
            TableState::new(DownloadsTable::new(view, column_widths.clone()), window, cx)
                .row_selectable(true)
                .col_selectable(false)
                .sortable(true)
                .col_resizable(true)
                .col_movable(false)
        });
        track_column_widths(cx, &table, column_widths);
        table.update(cx, |table, cx| {
            table
                .delegate_mut()
                .set_rows(download::load_records(&config.downloads_index()));
            table.refresh(cx);
        });
        Self {
            url,
            cookies,
            cookies_browse,
            paste,
            action,
            quality,
            subtitle_mode,
            subtitle_select,
            subtitle_cancel,
            subtitle_confirm,
            start,
            reset,
            terminate,
            table,
            clear_all,
            undo,
            sections: SectionScroll::default(),
            phase: Phase::Idle,
            progress,
            progress_visible: false,
            session: JobSession::default(),
            control: None,
            task: "",
            detail: SharedString::default(),
            summary: SharedString::default(),
            subtitle_detecting: false,
            subtitle_detect_generation: 0,
            subtitle_detected_title: String::new(),
            subtitle_detected_choices: Vec::new(),
            subtitle_detected_key: None,
            selected_subtitle: None,
            subtitle_dialog_open: false,
            start_after_subtitle_choice: false,
        }
    }
}

pub(crate) fn download_page(
    state: &mut DownloadPageState,
    palette: Palette,
    mode: ThemeMode,
    collapsed: bool,
    window: &Window,
    cx: &mut Context<AppView>,
) -> AnyElement {
    // 任务收尾期间 (`session` 还占着) 也不让改选项，避免看起来像能起新任务。
    let busy = state.session.active().is_some();
    // 三个控件等分一行：两道 8px 间隙由等分算法扣掉。
    let column_width = equal_column_width(window, !collapsed, 3, 8.);
    for select in [&state.action, &state.quality, &state.subtitle_mode] {
        select.update(cx, |select, cx| {
            select.set_width(column_width, cx);
            select.set_disabled(busy, cx);
        });
    }

    let mut page = h_flex().size_full();
    if !collapsed {
        page = page.child(page_nav(
            &NAV,
            state.sections.selected,
            palette,
            mode.is_dark(),
            cx,
            |this, index, cx| this.download.sections.select(index, cx),
        ));
    }
    page.child(page_body(
        "download-page",
        &state.sections,
        [
            form_section(state, palette, column_width),
            summary_section(state, palette, cx),
            manage_section(state, palette, cx),
        ],
    ))
    .into_any_element()
}

/// 第一节：链接、cookies、执行操作、按钮与进度条。
fn form_section(state: &DownloadPageState, palette: Palette, column_width: Pixels) -> AnyElement {
    // 任务收尾期间 (`session.active()` 还占着) 也不能再起一个：终止后旧线程可能仍在
    // 转写 / 总结，两个任务会共用同一个 Whisper 服务与下载目录。进度条与阶段文案
    // 一起留到结果抵达，由 `finish_job` 统一收掉。
    // 检测在线字幕与等待选择期间同样压住「开始」：确认后直接起任务的场景由
    // `session.active()` 继续压住，处理结束才恢复；取消或选完不起任务就立即放行。
    let start = state.start.show(
        state.session.active().is_none()
            && !state.subtitle_detecting
            && !state.subtitle_dialog_open,
    );
    let terminate = state.terminate.show(state.progress_visible);
    section(
        "下载视频",
        "请填写视频地址，支持 B 站与 YouTube 等平台的链接，YouTube 平台还需要额外提供 cookies.txt",
        palette,
    )
    .child(
        h_flex()
            .w_full()
            .items_end()
            .gap(px(8.))
            .mt(px(BLOCK_GAP_FIRST))
            .child(
                v_flex()
                    .flex_1()
                    .min_w(px(0.))
                    .gap(px(4.))
                    .child(div().text_sm().text_color(palette.text).child("视频链接"))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap(px(8.))
                            .child(div().flex_1().min_w(px(0.)).child(state.url.clone()))
                            .child(state.paste.clone())
                            .into_any_element(),
                    )
                    .into_any_element(),
            )
            .child(field_column(
                "cookies.txt 路径",
                palette,
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w(px(0.)).child(state.cookies.clone()))
                    .child(state.cookies_browse.clone())
                    .into_any_element(),
            ))
            .child(field_column("执行操作", palette, state.action.clone())),
    )
    .child(
        h_flex()
            .w_full()
            .items_end()
            .gap(px(8.))
            .mt(px(BLOCK_GAP))
            .child(div().w(column_width).child(field_column(
                "画质",
                palette,
                state.quality.clone(),
            )))
            .child(div().w(column_width).child(field_column(
                "若存在字幕",
                palette,
                state.subtitle_mode.clone(),
            ))),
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
                    .child(start)
                    .child(state.reset.clone()),
            )
            .child(terminate),
    )
    // 进度条只在任务运行期间挂上：用 when 而不是零高度的空 div 占位，否则那个
    // 空 div 也会吃走一节内部的 6px 间距，把「总结预览」顶上多撑出一道留白。
    .when(state.progress_visible, |this| {
        this.child(
            div()
                .w_full()
                .mt(px(BLOCK_GAP))
                .child(state.progress.clone()),
        )
    })
    .into_any_element()
}

/// 第二节：总结预览。
fn summary_section(
    state: &DownloadPageState,
    palette: Palette,
    cx: &mut Context<AppView>,
) -> AnyElement {
    section(
        "总结预览",
        "当前视频/音频下载完毕后，若选择了总结，可在下方预览",
        palette,
    )
    .child(summary_preview(state, palette, cx))
    .into_any_element()
}

/// 第三节：下载管理表格。
fn manage_section(
    state: &DownloadPageState,
    palette: Palette,
    cx: &mut Context<AppView>,
) -> AnyElement {
    section(
        "下载管理",
        "已下载的记录可以在下面进行管理，右击执行更多操作",
        palette,
    )
    .child(
        div()
            .w_full()
            .h(px(TABLE_HEIGHT))
            .mt(px(BLOCK_GAP_FIRST))
            .child(DataTable::new(&state.table).stripe(true).bordered(true)),
    )
    .child(
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .mt(px(BLOCK_GAP))
            .child(state.clear_all.clone())
            .child(state.undo.show(state.table.read(cx).delegate().can_undo())),
    )
    .into_any_element()
}

/// 总结预览：高度随内容长高，最矮与空态一致。
fn summary_preview(
    state: &DownloadPageState,
    palette: Palette,
    cx: &mut Context<AppView>,
) -> AnyElement {
    let markdown = summary_body(&state.summary);
    let empty = markdown.is_empty();
    div()
        .w_full()
        .min_h(px(SUMMARY_MIN_HEIGHT))
        .mt(px(BLOCK_GAP_FIRST))
        .rounded(palette.radius)
        .border_1()
        .border_color(palette.border)
        .overflow_hidden()
        .when(empty, |this| {
            // 空态与数据表格的口径一致：居中的大号图标，颜色压到六成。
            this.h(px(SUMMARY_MIN_HEIGHT))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(IconName::FileText)
                        .size_12()
                        .text_color(palette.muted.opacity(0.6)),
                )
        })
        .when(!empty, |this| {
            // 有内容时才挂右键菜单：空态没有可重置的东西。
            let view = cx.entity().downgrade();
            let markdown_for_copy = markdown.clone();
            this.child(
                div()
                    .id("summary-preview")
                    .w_full()
                    .context_menu(move |menu, _, _| {
                        // 菜单每次重绘都重建，闭包要能反复调用，所以在这里再克隆一次。
                        let view_for_copy = view.clone();
                        let view_for_reset = view.clone();
                        let markdown_for_copy = markdown_for_copy.clone();
                        menu.item(PopupMenuItem::new("复制全部").on_click(move |_, _, cx| {
                            view_for_copy
                                .update(cx, |this, cx| {
                                    this.copy_summary_preview(&markdown_for_copy, cx)
                                })
                                .ok();
                        }))
                        .item(PopupMenuItem::new("重置预览").on_click(move |_, _, cx| {
                            view_for_reset
                                .update(cx, |this, cx| this.reset_summary_preview(cx))
                                .ok();
                        }))
                    })
                    .child(summary_text_view(markdown, cx)),
            )
        })
        .into_any_element()
}

impl AppView {
    /// 「复制全部」：把当前预览的 Markdown 源代码原样写进剪贴板。
    pub(crate) fn copy_summary_preview(&mut self, markdown: &str, cx: &mut Context<Self>) {
        if markdown.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(markdown.to_string()));
        self.set_status("已复制总结预览", cx);
    }

    /// 「重置预览」：把预览区恢复成空态，磁盘上的 `summary.md` 不动。
    pub(crate) fn reset_summary_preview(&mut self, cx: &mut Context<Self>) {
        if self.download.summary.is_empty() {
            return;
        }
        self.download.summary = SharedString::default();
        self.set_status("已重置总结预览", cx);
    }

    /// 当前是否已经有任务占着 Whisper / 下载目录；返回 `false` 时已写好状态栏提示。
    ///
    /// 终止之后旧线程可能还在收尾 (转写或总结不可中断)，会话要等它把结果交回来才释放：
    /// 提前放行会让新任务和它抢同一个 Whisper 服务，旧任务已经落盘的记录也会丢。
    /// 因此「终止中」同样算占用，提示语不能写成「可开始新任务」。
    fn idle_for_new_job(&mut self, cx: &mut Context<Self>) -> bool {
        if self.download.session.active().is_none() {
            return true;
        }
        let message = if self.download.session.cancel_requested() {
            "正在终止上一个任务，请稍候"
        } else {
            "已有任务在进行中，请等待完成或点「终止」"
        };
        self.set_status(message, cx);
        false
    }

    /// 把剪贴板里的 http(s) 链接写进「视频链接」；普通文本不碰。
    pub(crate) fn paste_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            self.set_status("剪贴板里没有可粘贴的文本", cx);
            return;
        };
        let Some(text) = clipboard_link(&text) else {
            self.set_status("剪贴板里没有可识别的视频链接", cx);
            return;
        };

        let input = field_input(&self.download.url, cx);
        input.update(cx, |state, cx| state.set_value(text.clone(), window, cx));
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.set_status("已从剪贴板粘贴视频链接", cx);
    }

    /// 按当前表单起一次下载。
    pub(crate) fn start_download(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.start_download_now(cx);
    }

    fn start_download_now(&mut self, cx: &mut Context<Self>) {
        if !self.idle_for_new_job(cx) {
            return;
        }

        let (url, cookies_text, cookies) = match self.download_target(cx) {
            Ok(target) => target,
            Err(message) => {
                self.set_status(message, cx);
                return;
            }
        };

        let action = DownloadAction::from_index(
            self.download
                .action
                .read(cx)
                .selected_index()
                .unwrap_or(DownloadAction::DEFAULT_INDEX),
        );
        let quality = DownloadQuality::from_index(
            self.download.quality.read(cx).selected_index().unwrap_or(0),
        );
        let subtitle_mode = self.current_subtitle_mode(cx);
        let subtitle = if subtitle_mode.wants_subtitle() {
            match self
                .download
                .selected_subtitle
                .as_ref()
                .filter(|selected| selected.url == url && selected.cookies == cookies_text)
            {
                Some(selected) => Some(selected.choice.clone()),
                None => {
                    self.download.start_after_subtitle_choice = true;
                    if self.download.subtitle_detecting {
                        self.set_status("正在检测在线字幕，请稍候…", cx);
                    } else {
                        self.start_subtitle_detection(
                            url.clone(),
                            cookies_text.clone(),
                            cookies.clone(),
                            cx,
                        );
                    }
                    return;
                }
            }
        } else {
            None
        };
        self.download.start_after_subtitle_choice = false;

        self.start_job(
            JobTask::Download {
                url,
                cookies,
                action,
                quality,
                subtitle_mode,
                subtitle,
            },
            "下载",
            cx,
        );
    }

    /// 读取并校验当前表单里的链接与 cookies，供开始下载和字幕检测共用。
    fn download_target(&self, cx: &App) -> Result<(String, String, Option<PathBuf>), String> {
        let url = field_text(&self.download.url, cx).trim().to_string();
        if url.is_empty() {
            return Err("请先填写视频链接".to_string());
        }
        if !crate::net::is_http_url(&url) {
            return Err("视频链接必须以 http:// 或 https:// 开头".to_string());
        }
        let cookies_text = field_text(&self.download.cookies, cx).trim().to_string();
        let cookies = if cookies_text.is_empty() {
            None
        } else {
            let path = PathBuf::from(&cookies_text);
            if !path.is_file() {
                return Err(format!("cookies.txt 不存在：{cookies_text}"));
            }
            Some(path)
        };
        Ok((url, cookies_text, cookies))
    }

    fn current_subtitle_mode(&self, cx: &App) -> SubtitleMode {
        SubtitleMode::from_index(
            self.download
                .subtitle_mode
                .read(cx)
                .selected_index()
                .unwrap_or(SubtitleMode::DEFAULT_INDEX),
        )
    }

    fn clear_subtitle_detection(&mut self) {
        self.download.subtitle_detect_generation =
            self.download.subtitle_detect_generation.wrapping_add(1);
        self.download.subtitle_detecting = false;
        self.download.subtitle_detected_title.clear();
        self.download.subtitle_detected_choices.clear();
        self.download.subtitle_detected_key = None;
        self.download.selected_subtitle = None;
        self.download.subtitle_dialog_open = false;
        self.download.start_after_subtitle_choice = false;
    }

    fn reset_subtitle_mode(&mut self, cx: &mut Context<Self>) {
        self.download.subtitle_mode.update(cx, |select, cx| {
            select.set_selected(SubtitleMode::DEFAULT_INDEX, cx);
        });
        self.clear_subtitle_detection();
    }

    fn subtitle_mode_selected(&mut self, index: usize, cx: &mut Context<Self>) {
        let mode = SubtitleMode::from_index(index);
        self.clear_subtitle_detection();
        if !mode.wants_subtitle() {
            self.set_status("已忽略在线字幕", cx);
            return;
        }
        let (url, cookies_text, cookies) = match self.download_target(cx) {
            Ok(target) => target,
            Err(message) => {
                // 不能在这里同步回写 subtitle_mode：当前正处在它的 on_select 回调里，
                // 再次 update 会触发 GPUI 的重入借用 panic。推迟到下一轮再跳回「忽略」。
                self.set_status(message, cx);
                cx.spawn(async move |this, cx| {
                    this.update(cx, |this, cx| this.reset_subtitle_mode(cx))
                        .ok();
                })
                .detach();
                return;
            }
        };
        self.start_subtitle_detection(url, cookies_text, cookies, cx);
    }

    fn start_subtitle_detection(
        &mut self,
        url: String,
        cookies_text: String,
        cookies: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        let request = SubtitleDetectRequest {
            url: url.clone(),
            cookies,
            bin_dir: self.config.bin_dir(),
            ytdlp: self.settings.ytdlp.resolved.clone(),
            node: self.settings.node.resolved.clone(),
            preferred_language: self.config.whisper.language.clone(),
        };
        self.download.subtitle_detect_generation =
            self.download.subtitle_detect_generation.wrapping_add(1);
        let generation = self.download.subtitle_detect_generation;
        self.download.subtitle_detecting = true;
        self.download.subtitle_detected_title.clear();
        self.download.subtitle_detected_choices.clear();
        self.download.subtitle_detected_key = Some((url, cookies_text));
        self.download.selected_subtitle = None;
        self.download.subtitle_dialog_open = false;
        self.set_status("正在检测在线字幕…", cx);
        let receiver = download::spawn_subtitle_detection(request);
        cx.spawn(async move |this, cx| {
            let result = receiver
                .await
                .unwrap_or_else(|_| Err("字幕检测任务被中断".to_string()));
            this.update_in(cx, |this, _window, cx| {
                this.finish_subtitle_detection(generation, result, cx);
            })
            .ok();
        })
        .detach();
    }

    fn finish_subtitle_detection(
        &mut self,
        generation: u64,
        result: Result<SubtitleDetection, String>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.download.subtitle_detect_generation {
            return;
        }
        self.download.subtitle_detecting = false;
        match result {
            Ok(detection) if !detection.choices.is_empty() => {
                self.download.subtitle_detected_title = detection.title;
                self.download.subtitle_detected_choices = detection.choices;
                let labels: Vec<String> = self
                    .download
                    .subtitle_detected_choices
                    .iter()
                    .map(SubtitleChoice::label)
                    .collect();
                self.download.subtitle_select.update(cx, |select, cx| {
                    select.set_options(labels, cx);
                    select.set_selected(0, cx);
                });
                self.download.subtitle_dialog_open = true;
                self.set_status("请选择要使用的在线字幕", cx);
            }
            Ok(_) => {
                self.reset_subtitle_mode(cx);
                self.set_status("该视频没有可用的在线字幕", cx);
            }
            Err(error) => {
                self.reset_subtitle_mode(cx);
                self.set_status(
                    format!("检测在线字幕失败：{}", crate::net::redact_text(&error)),
                    cx,
                );
            }
        }
    }

    fn cancel_subtitle_choice(&mut self, cx: &mut Context<Self>) {
        self.reset_subtitle_mode(cx);
        self.set_status("已取消选择在线字幕", cx);
    }

    fn confirm_subtitle_choice(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.download.subtitle_select.read(cx).selected_index() else {
            return false;
        };
        let Some(choice) = self.download.subtitle_detected_choices.get(index).cloned() else {
            return false;
        };
        let Some((url, cookies)) = self.download.subtitle_detected_key.clone() else {
            return false;
        };
        self.download.selected_subtitle = Some(SelectedSubtitle {
            url,
            cookies,
            choice: choice.clone(),
        });
        self.download.subtitle_dialog_open = false;
        let should_start = self.download.start_after_subtitle_choice;
        self.download.start_after_subtitle_choice = false;
        self.set_status(format!("已选择在线字幕：{}", choice.label()), cx);
        if should_start {
            self.start_download_now(cx);
        }
        true
    }

    /// 在线字幕选择弹窗：铺在整页之上的自绘模态，卡片底色用不透明面板色。
    pub(crate) fn subtitle_dialog_overlay(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.download.subtitle_dialog_open {
            return div().into_any_element();
        }
        let palette = self.palette;
        // 视频名按弹窗内容宽度测量：三行装不下就在整段中点放省略号，开头与结尾都可见。
        let title_font_size = rems(SUBTITLE_TITLE_FONT_SIZE_REMS).to_pixels(window.rem_size());
        let title = middle_truncate(
            &self.download.subtitle_detected_title,
            SUBTITLE_TITLE_MAX_LINES,
            &mut |text| {
                measure_wrapped_text(
                    window,
                    cx,
                    text,
                    title_font_size,
                    px(SUBTITLE_TITLE_WRAP_WIDTH),
                )
            },
        );
        let select = self.download.subtitle_select.clone();
        let cancel = self.download.subtitle_cancel.clone();
        let confirm = self.download.subtitle_confirm.clone();
        div()
            .id("subtitle-dialog-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0., 0., 0., 0.35))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.cancel_subtitle_choice(cx)),
            )
            .child(
                div()
                    .w(px(SUBTITLE_DIALOG_WIDTH))
                    .rounded(palette.radius)
                    .bg(palette.panel)
                    .border_1()
                    .border_color(palette.border)
                    .p_5()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_, _, _, cx| cx.stop_propagation()),
                    )
                    .child(
                        v_flex()
                            .gap_4()
                            .child(
                                div()
                                    .text_lg()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(palette.text)
                                    .child("选择在线字幕"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(palette.muted)
                                    // 三行装不下时字符串里已经带中间省略号；这里的行数
                                    // 钳制与末端省略号只兜底测量偏乐观的情形。
                                    .line_clamp(SUBTITLE_TITLE_MAX_LINES)
                                    .text_ellipsis()
                                    .child(SharedString::from(title)),
                            )
                            .child(select)
                            .child(h_flex().gap_2().justify_end().child(cancel).child(confirm)),
                    ),
            )
            .into_any_element()
    }

    /// 起一个任务并开始轮询；`task` 决定这次要做哪几步。
    fn start_job(&mut self, task: JobTask, label: &'static str, cx: &mut Context<Self>) {
        // 右键菜单里的「重新转写 / 重新下载」也会走到这里，统一在入口挡住并发任务。
        if !self.idle_for_new_job(cx) {
            return;
        }

        // 需要转写时才有必要要求 Whisper；只总结已有转写时不需要。
        let needs_whisper = match &task {
            JobTask::Download {
                action,
                subtitle_mode,
                subtitle,
                ..
            } => {
                action.wants_transcript()
                    && !(subtitle_mode.uses_for_transcript() && subtitle.is_some())
            }
            JobTask::Retranscribe { .. } => true,
            JobTask::Resummarize { record } => {
                let visual_enabled = self
                    .config
                    .ai
                    .visual_check
                    .enabled(record.video.as_ref().is_some_and(|path| path.is_file()));
                !exists(&record.transcript) || (visual_enabled && !download::has_timeline(record))
            }
            // 补下视频 / 音频只走下载与合流，不碰 Whisper。
            JobTask::RedownloadVideo { .. } | JobTask::RedownloadAudio { .. } => false,
        };
        let whisper_exe = if needs_whisper {
            let Some(path) = self.settings.whisper.resolved.clone() else {
                self.set_status(
                    "未找到 Whisper-Server，请先在「设置 → 外部工具」里指定路径",
                    cx,
                );
                return;
            };
            path
        } else {
            self.settings.whisper.resolved.clone().unwrap_or_default()
        };

        let request = JobRequest {
            task,
            downloads_dir: self.config.downloads_dir(),
            bin_dir: self.config.bin_dir(),
            ffmpeg: self.settings.ffmpeg.resolved.clone(),
            ffprobe: self.settings.ffprobe.resolved.clone(),
            ytdlp: self.settings.ytdlp.resolved.clone(),
            node: self.settings.node.resolved.clone(),
            whisper_exe,
            whisper: self.config.whisper.clone(),
            ai: self.config.ai.clone(),
            whisper_service: self.whisper_service.clone(),
        };
        let signal = ProgressSignal::default();
        let events = signal.subscribe();
        let state: Arc<Mutex<JobState>> = Arc::new(Mutex::new(JobState {
            phase: Phase::Preparing,
            detail: "正在准备…".to_string(),
            signal,
            ..Default::default()
        }));
        let control = Arc::new(JobControl::new());

        // 任务号自增：旧任务即使还在收尾，它的轮询也会因为对不上号而退出。
        let job_id = self.download.session.start();
        self.download.control = Some(control.clone());
        self.download.progress_visible = true;
        self.download.phase = Phase::Preparing;
        self.download.task = label;
        self.download.detail = SharedString::default();
        self.download.progress.update(cx, |bar, cx| {
            bar.set_value(0., cx);
            bar.set_loading(false, cx);
        });
        self.set_status(format!("开始{label}…"), cx);
        download::spawn_job(request, state.clone(), control);

        spawn_progress_loop(
            cx,
            events,
            move |this, cx| {
                let snapshot = {
                    let mut guard = state.lock_recovered();
                    (
                        guard.phase,
                        guard.progress,
                        guard.indeterminate,
                        guard.detail.clone(),
                        guard.result.take(),
                    )
                };
                this.apply_job_progress(
                    job_id, snapshot.0, snapshot.1, snapshot.2, snapshot.3, snapshot.4, cx,
                )
            },
            |_, _| {},
        );
    }

    /// 把一次轮询到的快照写进界面；返回是否继续轮询。
    #[allow(clippy::too_many_arguments)]
    fn apply_job_progress(
        &mut self,
        job_id: u64,
        phase: Phase,
        progress: f32,
        indeterminate: bool,
        detail: String,
        result: Option<JobOutcome>,
        cx: &mut Context<Self>,
    ) -> bool {
        match self.download.session.poll(job_id, result) {
            // 已被新任务取代：这一轮之后不再更新界面。
            PollAction::Ignore => return false,
            // 点了「终止」：进度不再采纳，但必须继续轮询到 result 出现。
            // 后台线程可能还在转写 / 总结，提前退出轮询会把它的部分记录一起丢掉。
            //
            // 阶段仍要跟进：点终止时界面快照可能还是「下载中」，等它真的进入转写，
            // 这里补一次 `abort()` 关掉本进程启动的 Whisper 服务，让已经发出去的
            // HTTP 请求随连接断开而尽快失败。
            PollAction::WaitForResult => {
                if phase == Phase::Transcribing && self.download.phase != Phase::Transcribing {
                    self.whisper_service.abort();
                }
                self.download.phase = phase;
                return true;
            }
            PollAction::Finish { outcome, cancelled } => {
                self.absorb_outcome(*outcome, cx);
                self.finish_job(cx);
                if cancelled {
                    self.set_status("已终止当前任务", cx);
                }
                return false;
            }
            PollAction::Continue => {}
        }

        self.download.phase = phase;
        self.download.progress.update(cx, |bar, cx| {
            bar.set_value(progress, cx);
            bar.set_loading(phase.is_indeterminate() || indeterminate, cx);
        });
        if self.download.detail.as_ref() != detail {
            self.download.detail = detail.clone().into();
            if !detail.is_empty() && phase.is_busy() {
                self.status = detail.into();
            }
        }

        true
    }

    /// 收下任务产出：记录、总结预览、状态栏文案。
    fn absorb_outcome(&mut self, outcome: JobOutcome, cx: &mut Context<Self>) {
        if let Some(record) = outcome.record {
            self.download.table.update(cx, |table, cx| {
                table.delegate_mut().upsert(record);
                table.refresh(cx);
                cx.notify();
            });
            self.save_downloads(cx);
        }
        if let Some(summary) = outcome.summary {
            self.download.summary = summary.into();
        }

        if outcome.cancelled {
            return;
        }
        let label = self.download.task;
        match outcome.error {
            Some(error) => self.status = format!("{label}失败：{error}").into(),
            None => self.status = format!("{label}完成").into(),
        }
    }

    /// 收尾：进度条消失、任务号清空。
    fn finish_job(&mut self, cx: &mut Context<Self>) {
        self.download.session.finish();
        self.download.control = None;
        self.download.progress_visible = false;
        self.download.phase = Phase::Idle;
        self.download.progress.update(cx, |bar, cx| {
            bar.set_loading(false, cx);
            bar.set_value(0., cx);
        });
        cx.notify();
    }

    /// 终止当前任务：保持会话，等后台线程把结果交回来再收尾。
    ///
    /// 转写中的 HTTP 请求无法从 ureq 层取消，所以先关掉本进程启动的 Whisper
    /// 服务让请求断开；外部服务只清复用句柄。
    ///
    /// 这里**不能**提前 `session.finish()`：后台 `execute` 在取消时仍会带回
    /// 已经落盘的记录 (`JobOutcome { record, cancelled: true }`)，提前释放任务号会让
    /// 下一次轮询按旧编号丢弃它，音视频文件就只剩磁盘孤儿。保持 `terminating` 让
    /// 轮询走 `PollAction::WaitForResult`，结果抵达后由 `absorb_outcome` 收下记录。
    pub(crate) fn terminate_download(&mut self, cx: &mut Context<Self>) {
        if self.download.session.active().is_none() {
            self.set_status("当前没有正在进行的任务", cx);
            return;
        }
        if !self.download.session.request_cancel() {
            self.set_status("正在终止当前任务，请稍候", cx);
            return;
        }
        if let Some(control) = &self.download.control {
            control.cancel();
        }
        if self.download.phase == Phase::Transcribing {
            self.whisper_service.abort();
        }
        self.download.detail = "正在终止…".into();
        self.download.progress.update(cx, |bar, cx| {
            bar.set_loading(true, cx);
        });
        self.set_status("正在终止当前任务，等待后台收尾…", cx);
        cx.notify();
    }

    /// 重置：两个输入框清空，执行操作回到默认项。
    pub(crate) fn reset_download_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = field_input(&self.download.url, cx);
        url.update(cx, |state, cx| state.set_value(String::new(), window, cx));
        let cookies = field_input(&self.download.cookies, cx);
        cookies.update(cx, |state, cx| state.set_value(String::new(), window, cx));
        self.download.action.update(cx, |select, cx| {
            select.set_selected(DownloadAction::DEFAULT_INDEX, cx);
        });
        self.download
            .quality
            .update(cx, |select, cx| select.set_selected(0, cx));
        self.reset_subtitle_mode(cx);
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
                    let input = field_input(&this.download.cookies, cx);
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
            .download
            .table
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
                self.download.summary = text.into();
                self.download.sections.select(1, cx);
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

    /// 右键菜单的「补做」入口统一在这里分发。
    fn apply_record_fix(&mut self, row_ix: usize, fix: RecordFix, cx: &mut Context<Self>) {
        match fix {
            RecordFix::RedownloadVideo => self.redownload_video(row_ix, cx),
            RecordFix::RedownloadAudio => self.redownload_audio(row_ix, cx),
            RecordFix::Retranscribe => self.retranscribe(row_ix, cx),
            RecordFix::Resummarize => self.resummarize(row_ix, cx),
        }
    }

    /// 只补下视频：写回记录原来的目录，音频流只当合成输入。
    pub(crate) fn redownload_video(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let record = self.record_at(row_ix, cx);
        let Some(record) = record else {
            return;
        };
        self.start_job(JobTask::RedownloadVideo { record }, "下载视频", cx);
    }

    /// 只补下音频：写回记录原来的目录。
    pub(crate) fn redownload_audio(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let record = self.record_at(row_ix, cx);
        let Some(record) = record else {
            return;
        };
        self.start_job(JobTask::RedownloadAudio { record }, "下载音频", cx);
    }

    fn record_at(&self, row_ix: usize, cx: &App) -> Option<DownloadRecord> {
        self.download
            .table
            .read(cx)
            .delegate()
            .rows()
            .get(row_ix)
            .cloned()
    }

    /// 清空下载记录列表；磁盘上的文件原样保留。
    pub(crate) fn clear_downloads(&mut self, cx: &mut Context<Self>) {
        let removed = self.download.table.update(cx, |table, cx| {
            let removed = table.delegate_mut().clear();
            table.refresh(cx);
            cx.notify();
            removed
        });
        if removed == 0 {
            self.set_status("下载列表已经是空的", cx);
        } else {
            self.save_downloads(cx);
            self.set_status(format!("已清空下载列表，共移除 {removed} 条记录"), cx);
        }
    }

    /// 撤销最近一次删除或清空，并写回下载记录文件。
    pub(crate) fn undo_download(&mut self, cx: &mut Context<Self>) {
        let message = self.download.table.update(cx, |table, cx| {
            let message = table.delegate_mut().undo();
            if message.is_some() {
                table.refresh(cx);
                cx.notify();
            }
            message
        });
        match message {
            Some(message) => {
                self.save_downloads(cx);
                self.set_status(message, cx);
            }
            None => self.set_status("没有可撤销的删除", cx),
        }
    }

    /// 只删除记录，磁盘上的文件原样保留。
    pub(crate) fn remove_download(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let removed = self.download.table.update(cx, |table, cx| {
            let removed = table.delegate_mut().remove(row_ix);
            table.refresh(cx);
            cx.notify();
            removed
        });
        if let Some(record) = removed {
            self.save_downloads(cx);
            self.set_status(format!("已删除记录 {}", record.title), cx);
        }
    }

    fn save_downloads(&self, cx: &App) {
        let path = self.config.downloads_index();
        let records = self.download.table.read(cx).delegate().rows().to_vec();
        // 后台写盘：网络盘上几百条记录的 JSON 不能卡住界面。只让最后一次请求
        // 真正落盘，避免并发写乱序用旧数据盖掉新数据。
        let generation = RECORD_SAVE_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
        cx.background_spawn(async move {
            let _guard = RECORD_SAVE_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if RECORD_SAVE_GENERATION.load(Ordering::SeqCst) != generation {
                return;
            }
            download::save_records(&path, &records);
        })
        .detach();
    }
}

/// 从剪贴板文本里找出第一条 http(s) 链接。
///
/// 抖音的分享文案形如「3.58 复制打开抖音，看看【…】 https://v.douyin.com/xxx/
/// 复制此链接…」：链接可能独占一行，也可能夹在文案中间。按行扫描，取每条里第一条
/// 链接，到空白或中文句读为止。
fn clipboard_link(text: &str) -> Option<String> {
    text.lines().find_map(http_link_in)
}

/// 一行里的第一条 http(s) 链接；没有就返回 `None`。
fn http_link_in(line: &str) -> Option<String> {
    let start = line
        .find("http://")
        .into_iter()
        .chain(line.find("https://"))
        .min()?;
    let tail = &line[start..];
    let end = tail
        .find(|ch: char| ch.is_whitespace() || is_url_stop(ch))
        .unwrap_or(tail.len());
    let url = &tail[..end];
    // 只有协议头不算链接。
    (url.len() > "https://".len()).then(|| url.to_string())
}

/// 中文句读与括号：分享文案里紧跟在链接后面的这些字符不属于 URL。
fn is_url_stop(ch: char) -> bool {
    matches!(
        ch,
        '，' | '。'
            | '！'
            | '？'
            | '；'
            | '、'
            | '（'
            | '）'
            | '【'
            | '】'
            | '《'
            | '》'
            | '「'
            | '」'
            | '“'
            | '”'
            | '‘'
            | '’'
            | '…'
            | '"'
            | '<'
            | '>'
    )
}

/// 渲染总结前只丢掉 Markdown 的第一行，且仅当它是一级 (单个 `#`) 标题。
///
/// 模型不一定按提示词给标题：直接以「一句话概括」开头的总结不能把首行吃掉。
fn summary_body(text: &str) -> String {
    let text = text.trim_start_matches(['\r', '\n']);
    let Some((first, rest)) = text.split_once('\n') else {
        return text.to_string();
    };
    if is_level_one_heading(first) {
        rest.trim_start_matches(['\r', '\n']).to_string()
    } else {
        text.to_string()
    }
}

/// 严格按 CommonMark 的一级 ATX 标题判定：只有一个 `#`，后面必须是空格、制表符或行尾。
fn is_level_one_heading(line: &str) -> bool {
    let line = line.trim_start();
    let Some(rest) = line.strip_prefix('#') else {
        return false;
    };
    if rest.starts_with('#') {
        return false;
    }
    matches!(rest.as_bytes().first(), None | Some(b' ') | Some(b'\t'))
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

/// 超出 `max_lines` 行的文本在中间放省略号：保留开头与结尾，中段换成「…」。
///
/// `measure` 返回一段文本按目标宽度换行后的行数与最后一行的填充比例 (0..=1)，
/// 由调用方注入真实字体测量，单测里换成假测量。`max_lines` 按 2 起算：预算再小
/// 就排不下「开头 + 省略号 + 结尾」三段内容了。开头与结尾各占一半行宽，
/// 省略号的中心落在整段文字的中点 (三行时正好在第二行中间)。
fn middle_truncate(
    text: &str,
    max_lines: usize,
    measure: &mut dyn FnMut(&str) -> (usize, f32),
) -> String {
    if text.is_empty() || measure(text).0 <= max_lines {
        return text.to_string();
    }
    let max_lines = max_lines.max(2);
    // 拆分点都落在字符边界上，避免把多字节字符切坏。
    let bounds: Vec<usize> = text
        .char_indices()
        .map(|(index, _)| index)
        .chain(std::iter::once(text.len()))
        .collect();

    // 省略号自身的宽度，用来把「…」的中心而不是末尾对准整段中点。
    let ellipsis_width = measure("…").1;

    // 第一步：找末尾接省略号、且省略号中心不越过整段中点的最大前缀。
    // 空前缀必然放得下，全文加省略号必然放不下，二分两端的锚点不用再量。
    let center = max_lines as f32 / 2.;
    let mut fits_with_affix = |end: usize| {
        let mut candidate = text[..end].trim_end().to_string();
        candidate.push('…');
        let (lines, fill) = measure(&candidate);
        (lines - 1) as f32 + fill - ellipsis_width / 2. <= center
    };
    let (mut front_lo, mut front_hi) = (0, bounds.len() - 1);
    while front_hi - front_lo > 1 {
        let mid = (front_lo + front_hi) / 2;
        if fits_with_affix(bounds[mid]) {
            front_lo = mid;
        } else {
            front_hi = mid;
        }
    }
    let head = text[..bounds[front_lo]].trim_end();
    let prefix = format!("{head}…");

    // 第二步：找能装进 max_lines 行的最大后缀；起点压在头部之后，拼出来的内容
    // 不会与开头重复。后缀越长行数越多，从「放得下」的那一侧往回二分。
    let mut fits_with_tail = |start: usize| {
        let mut candidate = prefix.clone();
        candidate.push_str(text[start..].trim_start());
        measure(&candidate).0 <= max_lines
    };
    let (mut back_lo, mut back_hi) = (front_lo, bounds.len() - 1);
    while back_hi - back_lo > 1 {
        let mid = (back_lo + back_hi) / 2;
        if fits_with_tail(bounds[mid]) {
            back_hi = mid;
        } else {
            back_lo = mid;
        }
    }
    let tail = text[bounds[back_hi]..].trim_start();
    format!("{prefix}{tail}")
}

/// 按弹窗同款字体测量一段文本在给定宽度下换行后的行数与最后一行的填充比例。
fn measure_wrapped_text(
    window: &Window,
    cx: &App,
    text: &str,
    font_size: Pixels,
    wrap_width: Pixels,
) -> (usize, f32) {
    let font = window.text_style().font();
    let mut wrapper = cx.text_system().line_wrapper(font.clone(), font_size);
    // 折行点是下一行的起点，行数即折点数加一，最后一个折行点之后就是最后一行。
    let mut last_line_start = 0;
    let mut boundaries = 0usize;
    for boundary in wrapper.wrap_line(
        &[LineFragment::text(text)],
        wrap_width,
        IndentAdjustment::NoIndent,
    ) {
        last_line_start = boundary.ix;
        boundaries += 1;
    }
    let last_line = &text[last_line_start..];
    let last_line_width = if last_line.is_empty() {
        px(0.)
    } else {
        let run = TextRun {
            len: last_line.len(),
            font,
            ..Default::default()
        };
        window
            .text_system()
            .layout_line(last_line, font_size, &[run], None)
            .width
    };
    (boundaries + 1, (last_line_width / wrap_width).clamp(0., 1.))
}

#[cfg(test)]
mod tests {
    use super::{
        DownloadRecord, RecordFix, clipboard_link, middle_truncate, record_fixes, summary_body,
    };

    /// 测量行数与末行填充比例的假实现：全角字符占两个半角位，空格与全角字符
    /// 之后可以断行，宽度超了就在最近的断点折行，与真实排版的口径一致。
    fn fake_measure(text: &str, line_width: f64) -> (usize, f32) {
        let width_of = |ch: char| if (ch as u32) >= 0x2E80 { 2.0 } else { 1.0 };
        let mut lines = 1usize;
        let mut used = 0.;
        let mut break_at = None;
        for ch in text.chars() {
            let width = width_of(ch);
            if used + width > line_width && used > 0. {
                used = match break_at {
                    Some(at) => used - at + width,
                    None => width,
                };
                lines += 1;
                break_at = None;
            } else {
                used += width;
            }
            if ch == ' ' || (ch as u32) >= 0x2E80 {
                break_at = Some(used);
            }
        }
        (lines, (used / line_width).clamp(0., 1.) as f32)
    }

    #[test]
    fn middle_truncate_keeps_text_that_fits() {
        let mut measure = |text: &str| fake_measure(text, 6.);
        // 两行就装得下三行的预算，原样返回；空标题同样原样。
        assert_eq!(
            middle_truncate("一二三四五六", 3, &mut measure),
            "一二三四五六"
        );
        assert_eq!(middle_truncate("", 3, &mut measure), "");
    }

    #[test]
    fn middle_truncate_puts_the_ellipsis_in_the_middle() {
        // 四行的标题压到三行：开头与结尾各保留四个字，中段换成省略号。
        let mut measure = |text: &str| fake_measure(text, 6.);
        let truncated = middle_truncate("一二三四五六七八九十", 3, &mut measure);
        assert_eq!(truncated, "一二三四…七八九十");
        assert_eq!(fake_measure(&truncated, 6.).0, 3, "结果要装进三行");
        assert_eq!(truncated.matches('…').count(), 1, "省略号只有一个");
    }

    #[test]
    fn middle_truncate_centers_the_ellipsis_on_the_middle_line() {
        // 三行时省略号落在第二行的中间，而不是第二行的末尾。
        let mut measure = |text: &str| fake_measure(text, 6.);
        let truncated = middle_truncate("一二三四五六七八九十", 3, &mut measure);
        let ellipsis_ix = truncated.find('…').expect("结果里要有省略号");
        let through_ellipsis = &truncated[..ellipsis_ix + '…'.len_utf8()];
        let (lines, fill) = fake_measure(through_ellipsis, 6.);
        assert_eq!(lines, 2, "省略号要落在第二行：{truncated}");
        assert!(
            (fill - 0.5).abs() < 0.2,
            "省略号要在第二行中间：{truncated}，第二行用到 {fill}"
        );
    }

    #[test]
    fn middle_truncate_keeps_both_ends_visible() {
        let mut measure = |text: &str| fake_measure(text, 6.);
        let text = "一段特别长的视频标题压到三行以内开头与结尾都要能看到";
        let truncated = middle_truncate(text, 3, &mut measure);
        assert!(truncated.starts_with('一'), "开头要保留：{truncated}");
        assert!(truncated.ends_with('到'), "结尾要保留：{truncated}");
        assert!(
            fake_measure(&truncated, 6.).0 <= 3,
            "结果要装进三行：{truncated}"
        );
    }

    #[test]
    fn middle_truncate_does_not_leave_spaces_around_the_ellipsis() {
        let mut measure = |text: &str| fake_measure(text, 6.);
        let truncated = middle_truncate("abcd efgh ijkl mnop qrst", 2, &mut measure);
        assert!(!truncated.contains(" …"), "省略号前不留空格：{truncated}");
        assert!(!truncated.contains("… "), "省略号后不留空格：{truncated}");
        assert_eq!(
            fake_measure(&truncated, 6.).0,
            2,
            "结果要装进两行：{truncated}"
        );
    }

    fn download_record(id: u64, title: &str) -> DownloadRecord {
        DownloadRecord {
            id,
            title: title.to_string(),
            url: "https://example.com/v".to_string(),
            cookies: None,
            folder: std::env::temp_dir(),
            downloaded_at: "2026-10-18 09:00".to_string(),
            video: None,
            audio: None,
            transcript: None,
            summary: None,
            present: [false; 4],
        }
    }

    #[test]
    fn download_list_undoes_remove_and_clear() {
        let mut table = super::DownloadsTable::new(
            gpui_kit::WeakEntity::new_invalid(),
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
        );
        table.set_rows(vec![
            download_record(1, "第一条"),
            download_record(2, "第二条"),
        ]);
        assert!(!table.can_undo(), "初始没有可撤销的删除");
        assert!(table.remove(0).is_some());
        assert!(table.can_undo(), "删除后应启用撤销");
        assert_eq!(
            table.undo().as_deref(),
            Some("已撤销删除 第一条"),
            "撤销后应恢复删除的记录"
        );
        assert_eq!(table.rows().len(), 2);
        assert!(!table.can_undo(), "撤销掉最后一条后应禁用");

        assert_eq!(table.clear(), 2);
        assert!(table.can_undo());
        table.upsert(download_record(3, "清空后新增"));
        assert_eq!(
            table.undo().as_deref(),
            Some("已撤销清空，恢复 2 条记录"),
            "清空后新增的记录不能被撤销覆盖"
        );
        assert_eq!(table.rows().len(), 3);
        assert_eq!(
            table.rows().iter().map(|row| row.id).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn only_missing_files_get_a_fix_item() {
        let dir = std::env::temp_dir().join("video-toolbox-record-fixes");
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("video.mp4");
        std::fs::write(&video, b"").unwrap();

        let record = DownloadRecord {
            id: 1,
            title: "示例".to_string(),
            url: "https://example.com/v".to_string(),
            cookies: None,
            folder: dir.clone(),
            downloaded_at: "2026-10-18 09:00".to_string(),
            video: Some(video),
            audio: None,
            transcript: None,
            summary: None,
            present: [false; 4],
        };
        assert_eq!(
            record_fixes(&record),
            vec![
                RecordFix::RedownloadAudio,
                RecordFix::Retranscribe,
                RecordFix::Resummarize
            ]
        );
    }

    #[test]
    fn only_the_first_http_link_is_pasted() {
        assert_eq!(
            clipboard_link(" https://www.bilibili.com/video/BV1x\n多余的行"),
            Some("https://www.bilibili.com/video/BV1x".to_string())
        );
        assert_eq!(
            clipboard_link("http://example.com/a"),
            Some("http://example.com/a".to_string())
        );
        assert_eq!(clipboard_link("这是一段普通文本"), None);
        assert_eq!(clipboard_link(""), None);
    }

    #[test]
    fn douyin_share_text_can_have_the_link_after_the_first_line() {
        // 分享文案首行是「复制打开抖音…」，链接在第二行。
        let text = "3.58 复制打开抖音，看看【作者A的作品】\nhttps://v.douyin.com/iRNBho6u/ 复制此链接，打开抖音搜索";
        assert_eq!(
            clipboard_link(text),
            Some("https://v.douyin.com/iRNBho6u/".to_string())
        );

        // 链接与文案在同一行：取到中文标点为止。
        assert_eq!(
            clipboard_link("看看这个 https://www.bilibili.com/video/BV1x，很不错"),
            Some("https://www.bilibili.com/video/BV1x".to_string())
        );
        assert_eq!(
            clipboard_link("复制打开抖音 https://v.douyin.com/abc/ 直接观看"),
            Some("https://v.douyin.com/abc/".to_string())
        );
        // 只有协议头不算链接。
        assert_eq!(clipboard_link("https://"), None);
    }

    #[test]
    fn only_a_level_one_heading_is_dropped_before_rendering() {
        assert_eq!(summary_body("# 标题\n\n正文"), "正文");
        assert_eq!(summary_body("## 标题\n\n正文"), "## 标题\n\n正文");
        assert_eq!(summary_body("## 标题\n- 一\n- 二"), "## 标题\n- 一\n- 二");
        assert_eq!(summary_body("\n\n### 三级标题\n正文"), "### 三级标题\n正文");
        // 不是标题的第一行必须保留，否则「先用一句话概括」会被吃掉。
        assert_eq!(summary_body("先说结论\n\n正文"), "先说结论\n\n正文");
        assert_eq!(summary_body("只有一行"), "只有一行");
        // `#标题` 不符合 CommonMark 的 ATX 标题写法，不应被丢弃。
        assert_eq!(summary_body("#标题\n正文"), "#标题\n正文");
        assert_eq!(summary_body(""), "");
    }
}
