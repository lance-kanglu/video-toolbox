//! 应用外壳：顶栏、状态栏、页面切换与跨页面状态。
//!
//! 只有一根视图实体：页面都是它的渲染分支，输入框、分段控件与表格各是独立实体。
//! 表格的右键菜单拿不到外壳，所以委托里存一份 `WeakEntity<AppView>` 把动作送回来。

use crate::config::{Config, WHISPER_DEVICES, WHISPER_LANGUAGES, WHISPER_MODELS};
use crate::convert;
use crate::download::{self, DownloadAction, DownloadQuality, JobControl, Phase};
use crate::icon_toggle::{IconToggle, startup_pinned};
use crate::pages::SectionScroll;
use crate::pages::convert::ConvertTable;
use crate::pages::download::DownloadsTable;
use crate::pages::settings::WhisperChoice;
use crate::platform::TitlebarAppearance;
use crate::probe::{MediaEntry, Tools as AnalyzeTools};
use crate::theme::{self, Palette};
use crate::tools::{self, Tool};
use crate::whisper::WhisperService;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, TableDelegate, TableEvent, TableState};
use gpui_kit::component::{ActiveTheme as _, ThemeMode, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit_skeuomorph::{
    ChoiceCheckbox, DoubleBorderField, DoubleBorderInput, GradientButton, GradientSegmented,
    GradientSelect, TextNudge, ThemeProgress,
};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// 启动时切到某一页，供截图核对构造确定的画面。
pub const PAGE_ENV: &str = "VIDEO_TOOLBOX_PAGE";
const TOP_BAR_HEIGHT: f32 = 48.;
const STATUS_BAR_HEIGHT: f32 = 26.;
/// 配置写盘的防抖窗口：连续输入时只在停手后落盘一次。
const CONFIG_SAVE_DELAY: Duration = Duration::from_millis(400);
/// 工具路径解析的防抖窗口：停手后再扫 PATH，别在每个按键上同步走一遍。
const TOOL_RESOLVE_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    Info,
    Download,
    Convert,
    Settings,
}

impl Page {
    pub(crate) const ALL: [&'static str; 4] = ["信息", "下载", "转换", "设置"];

    pub(crate) fn index(self) -> usize {
        match self {
            Page::Info => 0,
            Page::Download => 1,
            Page::Convert => 2,
            Page::Settings => 3,
        }
    }

    fn from_index(index: usize) -> Self {
        match index {
            1 => Page::Download,
            2 => Page::Convert,
            3 => Page::Settings,
            _ => Page::Info,
        }
    }

    fn from_env() -> Option<Self> {
        let key = std::env::var(PAGE_ENV).ok()?;
        match key.trim().to_ascii_lowercase().as_str() {
            "info" | "信息" => Some(Page::Info),
            "download" | "下载" => Some(Page::Download),
            "convert" | "转换" => Some(Page::Convert),
            "settings" | "设置" => Some(Page::Settings),
            _ => None,
        }
    }
}

/// 外部工具的一整套控件：库提供的单行输入框、两个按钮与当前生效路径。
pub(crate) struct ToolField {
    pub(crate) tool: Tool,
    /// 双层边框输入框组件；单行输入状态由组件持有，宿主需要时再取回。
    pub(crate) field: Entity<DoubleBorderInput>,
    pub(crate) browse: Entity<GradientButton>,
    pub(crate) auto_button: Entity<GradientButton>,
    /// 当前真正会拿去调用的可执行文件；`None` 表示没找到。
    pub(crate) resolved: Option<PathBuf>,
}

impl ToolField {
    fn new(
        tool: Tool,
        stored: Option<&str>,
        weak: WeakEntity<AppView>,
        bin_dir: &Path,
        window: &mut Window,
        cx: &mut Context<AppView>,
    ) -> Self {
        // 环境变量 → PATH → 配置目录下由程序托管的那一份 (下载回来的 ffmpeg / yt-dlp)。
        let detected = tools::detect(tool).or_else(|| {
            let bundled = tools::bundled_path(bin_dir, tool);
            bundled.is_file().then_some(bundled)
        });
        let manual = stored
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        // 有手动指定就用手动路径，否则跟随自动检测结果。
        let resolved = match &manual {
            Some(text) => tools::resolve_user_path(text),
            None => detected.clone(),
        };
        let initial = manual.or_else(|| detected.as_ref().map(|path| display_path(path)));

        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tool.placeholder())
                .clean_on_escape()
        });
        if let Some(text) = &initial {
            input.update(cx, |state, cx| state.set_value(text.clone(), window, cx));
        }

        // 输入状态交给样式库组件持有：边框、聚焦环、右键菜单都由组件负责。
        let field = cx.new(|cx| DoubleBorderInput::new(input, window, cx));

        let browse = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("浏览")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.browse_tool(tool, cx)).ok();
                    })
            })
        };
        let auto_button = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("自动")
                    .on_click(move |_, window, cx| {
                        weak.update(cx, |this, cx| this.auto_tool(tool, window, cx))
                            .ok();
                    })
            })
        };

        Self {
            tool,
            field,
            browse,
            auto_button,
            resolved,
        }
    }

    /// 从样式库组件里取回它绑定的单行输入状态。
    pub(crate) fn input(&self, cx: &App) -> Entity<InputState> {
        match self.field.read(cx).field() {
            DoubleBorderField::Input(input) => input.clone(),
            DoubleBorderField::Textarea(_) => unreachable!("工具路径只使用单行输入"),
        }
    }
}

/// 取双层边框输入框绑定的单行输入状态。
pub(crate) fn field_input(field: &Entity<DoubleBorderInput>, cx: &App) -> Entity<InputState> {
    match field.read(cx).field() {
        DoubleBorderField::Input(input) => input.clone(),
        DoubleBorderField::Textarea(_) => unreachable!("这里只处理单行输入框"),
    }
}

/// 取单行输入框里的文字。
pub(crate) fn field_text(field: &Entity<DoubleBorderInput>, cx: &App) -> String {
    field_input(field, cx).read(cx).value().to_string()
}

/// 新建一枚带初值的单行输入框；`masked` 为真时带「显示 / 隐藏」按钮。
fn text_field(
    cx: &mut Context<AppView>,
    window: &mut Window,
    value: &str,
    placeholder: &'static str,
    masked: bool,
) -> Entity<DoubleBorderInput> {
    text_field_inner(cx, window, value, placeholder, masked, false)
}

/// 右侧带「小叉」清空按钮的单行输入框：有内容时出现，点一下就清空并保持焦点。
fn cleanable_text_field(
    cx: &mut Context<AppView>,
    window: &mut Window,
    value: &str,
    placeholder: &'static str,
) -> Entity<DoubleBorderInput> {
    text_field_inner(cx, window, value, placeholder, false, true)
}

fn text_field_inner(
    cx: &mut Context<AppView>,
    window: &mut Window,
    value: &str,
    placeholder: &'static str,
    masked: bool,
    cleanable: bool,
) -> Entity<DoubleBorderInput> {
    let state = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .clean_on_escape()
            .masked(masked)
    });
    if !value.is_empty() {
        state.update(cx, |state, cx| state.set_value(value, window, cx));
    }
    cx.new(|cx| {
        DoubleBorderInput::new(state.clone(), window, cx).map_input(move |input| {
            let input = if masked { input.mask_toggle() } else { input };
            if cleanable {
                input.cleanable(true)
            } else {
                input
            }
        })
    })
}

/// 新建一枚带初值的多行输入框。
fn text_area(
    cx: &mut Context<AppView>,
    window: &mut Window,
    value: &str,
    placeholder: &'static str,
) -> Entity<DoubleBorderInput> {
    let state = cx.new(|cx| {
        TextareaState::new(window, cx)
            .placeholder(placeholder)
            .auto_grow(3, 8)
    });
    state.update(cx, |state, cx| state.set_value(value, window, cx));
    cx.new(|cx| DoubleBorderInput::new(state.clone(), window, cx))
}

/// 可撤销的操作：删除一行，或一次清空整张表。
enum UndoAction {
    Delete {
        order: u64,
        entry: MediaEntry,
    },
    Clear {
        entries: Vec<(u64, MediaEntry)>,
        sort: Option<(usize, ColumnSort)>,
    },
}

/// 详情表格的委托：行数据在这里，右键菜单通过弱引用把动作送回外壳。
pub(crate) struct EntriesTable {
    pub(crate) entries: Vec<MediaEntry>,
    /// 插入顺序：排序回到 `Default` 时按它恢复原始顺序。
    order: Vec<u64>,
    next_order: u64,
    /// 当前排序列与方向；新行插入后按它重新排一次，刷新时也用它还原表头图标。
    sort: Option<(usize, ColumnSort)>,
    /// 用户拖出来的列宽；表格刷新时用它覆盖列定义里的默认宽度。
    widths: Rc<RefCell<Vec<Pixels>>>,
    undo: Vec<UndoAction>,
    view: WeakEntity<AppView>,
}

impl EntriesTable {
    fn new(view: WeakEntity<AppView>, widths: Rc<RefCell<Vec<Pixels>>>) -> Self {
        Self {
            entries: Vec::new(),
            order: Vec::new(),
            next_order: 0,
            sort: None,
            widths,
            undo: Vec::new(),
            view,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// 追加一行，并记下它的插入顺序；当前有排序时立刻排到正确位置。
    pub(crate) fn push(&mut self, entry: MediaEntry) {
        self.entries.push(entry);
        self.order.push(self.next_order);
        self.next_order += 1;
        if let Some((col_ix, sort)) = self.sort {
            self.sort_rows(col_ix, sort);
        }
    }

    /// 删除一行并记一次撤销点。
    pub(crate) fn remove(&mut self, row_ix: usize) -> Option<MediaEntry> {
        if row_ix >= self.entries.len() {
            return None;
        }
        let order = self.order.remove(row_ix);
        let entry = self.entries.remove(row_ix);
        self.undo.push(UndoAction::Delete {
            order,
            entry: entry.clone(),
        });
        Some(entry)
    }

    /// 清空并返回移除的行数。整次清空只记一个撤销点。
    pub(crate) fn clear(&mut self) -> usize {
        let count = self.entries.len();
        if count == 0 {
            return 0;
        }

        let entries: Vec<(u64, MediaEntry)> = self
            .order
            .iter()
            .copied()
            .zip(self.entries.drain(..))
            .collect();
        self.order.clear();
        let sort = self.sort.take();
        self.undo.push(UndoAction::Clear { entries, sort });
        count
    }

    /// 撤销上一次删除或清空；返回给状态栏的一句话。
    pub(crate) fn undo(&mut self) -> Option<String> {
        match self.undo.pop()? {
            UndoAction::Delete { order, entry } => {
                let name = entry.file_name.clone();
                self.entries.push(entry);
                self.order.push(order);
                self.resort_current();
                Some(format!("已撤销删除 {name}"))
            }
            UndoAction::Clear { entries, sort } => {
                let count = entries.len();
                // 清空之后可能又拖入了新文件：把恢复的旧行与现有行合并，再按当前排序落位。
                let mut restored = entries;
                restored.extend(self.order.iter().copied().zip(self.entries.drain(..)));
                self.order = restored.iter().map(|(order, _)| *order).collect();
                self.entries = restored.into_iter().map(|(_, entry)| entry).collect();
                self.sort = sort;
                self.resort_current();
                Some(format!("已撤销清空，恢复 {count} 条"))
            }
        }
    }

    /// 按表格当前顺序去重信息标签，供「全部复制」使用。
    pub(crate) fn unique_tags(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut tags = Vec::new();
        for entry in &self.entries {
            if seen.insert(entry.tag.as_str()) {
                tags.push(entry.tag.clone());
            }
        }
        tags
    }

    /// 按当前排序重排；没有排序时按插入顺序还原。
    fn resort_current(&mut self) {
        match self.sort {
            Some((col_ix, sort)) => self.sort_rows(col_ix, sort),
            None => self.sort_rows(0, ColumnSort::Default),
        }
    }

    /// 按某一列重排；插入顺序与行数据成对搬运，回到 `Default` 时能还原。
    fn sort_rows(&mut self, col_ix: usize, sort: ColumnSort) {
        let mut rows: Vec<(u64, MediaEntry)> = self
            .order
            .iter()
            .copied()
            .zip(self.entries.drain(..))
            .collect();
        match sort {
            ColumnSort::Ascending => rows.sort_by(|(order_a, a), (order_b, b)| {
                cell_text(a, col_ix)
                    .cmp(cell_text(b, col_ix))
                    .then_with(|| order_a.cmp(order_b))
            }),
            ColumnSort::Descending => rows.sort_by(|(order_a, a), (order_b, b)| {
                cell_text(b, col_ix)
                    .cmp(cell_text(a, col_ix))
                    .then_with(|| order_a.cmp(order_b))
            }),
            ColumnSort::Default => rows.sort_by_key(|(order, _)| *order),
        }
        self.order = rows.iter().map(|(order, _)| *order).collect();
        self.entries = rows.into_iter().map(|(_, entry)| entry).collect();
    }
}

/// 某一列显示的文本；渲染与排序共用同一份口径。
fn cell_text(entry: &MediaEntry, col_ix: usize) -> &str {
    match col_ix {
        0 => &entry.file_name,
        1 => &entry.container,
        2 => &entry.video_codec,
        3 => &entry.resolution,
        4 => &entry.audio_codec,
        _ => &entry.audio_meta,
    }
}

impl TableDelegate for EntriesTable {
    fn columns_count(&self, _: &App) -> usize {
        6
    }

    fn rows_count(&self, _: &App) -> usize {
        self.entries.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let column = match col_ix {
            0 => Column::new("file_name", "文件名").width(px(270.)),
            1 => Column::new("container", "容器类型").width(px(96.)),
            2 => Column::new("video_codec", "视频流编码").width(px(108.)),
            3 => Column::new("resolution", "分辨率与色深").width(px(150.)),
            4 => Column::new("audio_codec", "音频流编码").width(px(130.)),
            _ => Column::new("audio_meta", "采样率与码率").width(px(168.)),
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
        self.sort_rows(col_ix, sort);
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(entry) = self.entries.get(row_ix) else {
            return div().into_any_element();
        };
        div()
            .truncate()
            .child(cell_text(entry, col_ix).to_string())
            .into_any_element()
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(entry) = self.entries.get(row_ix) else {
            return menu;
        };
        let path = entry.path.clone();
        let view = self.view.clone();
        let view_for_delete = self.view.clone();
        // 删除是不可逆操作：用主题的语义色 (danger) 标出来，菜单项本身不带图标。
        let danger = cx.theme().danger;

        menu.item(PopupMenuItem::new("打开目录").on_click(move |_, _, cx| {
            // 定位到这一行的源文件：资源管理器打开它所在的目录并选中它。
            cx.reveal_path(&path);
        }))
        .item(
            PopupMenuItem::new("复制信息标签").on_click(move |_, _, cx| {
                view.update(cx, |this, cx| this.copy_entry(row_ix, cx)).ok();
            }),
        )
        // 删除项单独隔开，避免和上面的普通操作挨在一起被误点。
        .separator()
        .item(
            PopupMenuItem::element(move |_, _| div().text_color(danger).child("删除条目"))
                .on_click(move |_, _, cx| {
                    view_for_delete
                        .update(cx, |this, cx| this.remove_entry(row_ix, cx))
                        .ok();
                }),
        )
    }
}

pub(crate) struct AppView {
    pub(crate) page: Page,
    pub(crate) palette: Palette,
    pub(crate) mode: ThemeMode,
    primary: Option<u32>,
    /// 用户手动切过深浅色，此后系统主题变化不再跟随。
    pub(crate) mode_override: bool,
    nav: Entity<GradientSegmented>,
    mode_switch: Entity<GradientSegmented>,
    /// 顶栏右侧的置顶开关：按钮自己记住置顶态，外壳只负责改窗口层级并回报状态栏。
    pin: Entity<IconToggle>,
    /// 顶栏左侧的导航栏折叠开关：`on` 表示「下载 / 转换 / 设置」三页的左侧导航已收起。
    nav_toggle: Entity<IconToggle>,
    /// 信息页表格下方的操作按钮：左侧选择文件与批量操作，右侧撤销。
    pub(crate) info_pick: Entity<GradientButton>,
    pub(crate) copy_all: Entity<GradientButton>,
    pub(crate) clear_all: Entity<GradientButton>,
    pub(crate) undo: Entity<GradientButton>,
    pub(crate) table: Entity<TableState<EntriesTable>>,
    pub(crate) pending: usize,
    pub(crate) status: SharedString,
    pub(crate) ffmpeg: ToolField,
    pub(crate) ffprobe: ToolField,
    pub(crate) mediainfo: ToolField,
    pub(crate) whisper: ToolField,
    pub(crate) ytdlp: ToolField,
    pub(crate) node: ToolField,

    // —— 下载页 ——
    pub(crate) download_url: Entity<DoubleBorderInput>,
    pub(crate) download_cookies: Entity<DoubleBorderInput>,
    pub(crate) download_cookies_browse: Entity<GradientButton>,
    /// 视频链接输入框后面的「粘贴」按钮。
    pub(crate) download_paste: Entity<GradientButton>,
    /// 下载页的两个下拉菜单：状态在组件自己身上，选中项直接从实体读。
    pub(crate) download_action: Entity<GradientSelect>,
    pub(crate) download_quality: Entity<GradientSelect>,
    pub(crate) download_start: Entity<GradientButton>,
    /// 任务进行中替换用的禁用版「开始」。
    pub(crate) download_start_disabled: Entity<GradientButton>,
    pub(crate) download_reset: Entity<GradientButton>,
    pub(crate) download_terminate: Entity<GradientButton>,
    /// 没有任务时替换用的禁用版「终止」。
    pub(crate) download_terminate_disabled: Entity<GradientButton>,
    pub(crate) download_table: Entity<TableState<DownloadsTable>>,
    /// 下载页右栏的滚动位置与当前选中节：窗口最小 600 × 400 时几节内容会超出高度。
    pub(crate) download_sections: SectionScroll,
    pub(crate) download_phase: Phase,
    /// 主题色进度条只在任务运行期间挂在页面上。
    pub(crate) download_progress: Entity<ThemeProgress>,
    pub(crate) download_progress_visible: bool,
    /// 当前轮询的任务号；启动新任务时自增，旧任务的迟到结果会被丢掉。
    pub(crate) download_job: Option<u64>,
    pub(crate) download_job_counter: u64,
    pub(crate) download_control: Option<Arc<JobControl>>,
    /// 用户点了「终止」：忽略随后到达的阶段与进度，只保留可能的部分记录。
    pub(crate) download_cancelled: bool,
    /// 当前任务的短名：下载 / 转写 / 总结，用来拼状态栏文案。
    pub(crate) download_task: &'static str,
    /// 当前阶段的说明文字，只用于状态栏，进度条本身不带标签。
    pub(crate) download_detail: SharedString,
    pub(crate) download_summary: SharedString,
    /// 本进程启动的 Whisper 服务；窗口关闭时随实体一起 kill。
    pub(crate) whisper_service: Arc<WhisperService>,

    // —— 转换页 ——
    /// 转换页四个下拉菜单；预设切换时直接 set_options / set_selected。
    pub(crate) convert_preset_select: Entity<GradientSelect>,
    pub(crate) convert_speed_select: Entity<GradientSelect>,
    pub(crate) convert_pix_fmt_select: Entity<GradientSelect>,
    pub(crate) convert_audio_select: Entity<GradientSelect>,
    /// 当前预设下标；预设一变就按它重置速度、像素格式与 CRF。
    pub(crate) convert_preset: usize,
    pub(crate) convert_crf: Entity<DoubleBorderInput>,
    pub(crate) convert_audio_bitrate: Entity<DoubleBorderInput>,
    pub(crate) convert_output: Entity<DoubleBorderInput>,
    /// 设置页的「转换保存目录」：转换输出目录的默认值。
    pub(crate) convert_dir: Entity<DoubleBorderInput>,
    pub(crate) convert_dir_browse: Entity<GradientButton>,
    /// 勾选「输出到源目录」之前输入框里的路径，取消勾选时恢复。
    pub(crate) convert_output_kept: String,
    pub(crate) convert_source_mode: bool,
    pub(crate) convert_to_source: Entity<ChoiceCheckbox>,
    /// 转换进行中替换用的禁用版「输出到源目录」复选框。
    pub(crate) convert_to_source_disabled: Entity<ChoiceCheckbox>,
    pub(crate) convert_browse: Entity<GradientButton>,
    /// 勾上「输出到源目录」时替换用的禁用版「浏览」按钮。
    pub(crate) convert_browse_disabled: Entity<GradientButton>,
    pub(crate) convert_open: Entity<GradientButton>,
    /// 转换页的「选择文件」：不拖放时的键盘 / 触控板入口。
    pub(crate) convert_pick: Entity<GradientButton>,
    pub(crate) convert_start: Entity<GradientButton>,
    /// 转换进行中替换用的禁用版「开始」。
    pub(crate) convert_start_disabled: Entity<GradientButton>,
    pub(crate) convert_pause: Entity<GradientButton>,
    /// 空闲时替换用的禁用版「暂停」。
    pub(crate) convert_pause_disabled: Entity<GradientButton>,
    pub(crate) convert_abort: Entity<GradientButton>,
    /// 空闲时替换用的禁用版「中止」。
    pub(crate) convert_abort_disabled: Entity<GradientButton>,
    pub(crate) convert_table: Entity<TableState<ConvertTable>>,
    /// 转换页右栏的滚动位置与当前选中节。
    pub(crate) convert_sections: SectionScroll,
    pub(crate) convert_echo: SharedString,
    pub(crate) convert_echo_revision: u64,
    /// 各行的 `revision` 之和：变了才重绘表格，避免空闲时每 100 毫秒白刷一次。
    pub(crate) convert_row_revision: u64,
    /// 正在探测字幕的视频数。
    pub(crate) convert_pending: usize,
    pub(crate) convert_running: bool,
    /// 暂停已点击：按钮立即禁用，等当前文件跑完再真正停下。
    pub(crate) convert_pausing: bool,
    pub(crate) convert_job_counter: u64,
    pub(crate) convert_active_job: Option<u64>,
    pub(crate) convert_cancel: Option<Arc<AtomicBool>>,
    /// 用户点了「暂停」：后台线程在下一个文件边界处停下。
    pub(crate) convert_pause_signal: Option<Arc<AtomicBool>>,

    // —— 设置页新增控件 ——
    /// Whisper 三个下拉菜单：各自持有选中项，回调直接写配置。
    pub(crate) whisper_model_select: Entity<GradientSelect>,
    pub(crate) whisper_language_select: Entity<GradientSelect>,
    pub(crate) whisper_device_select: Entity<GradientSelect>,
    pub(crate) downloads_dir: Entity<DoubleBorderInput>,
    pub(crate) downloads_dir_browse: Entity<GradientButton>,
    /// 配置目录：只读展示 (禁用输入框) + 「打开」，不参与编辑。
    pub(crate) config_dir_field: Entity<DoubleBorderInput>,
    pub(crate) config_dir_open: Entity<GradientButton>,
    pub(crate) ai_base_url: Entity<DoubleBorderInput>,
    pub(crate) ai_key: Entity<DoubleBorderInput>,
    pub(crate) ai_model: Entity<DoubleBorderInput>,
    pub(crate) ai_prompt: Entity<DoubleBorderInput>,

    /// 程序写输入框 (自动 / 浏览) 时置位，避免把写入当成用户编辑。
    suppress_tool_change: bool,
    /// 每个工具的解析代数：只有最新一次编辑对应的后台结果会生效。
    tool_generations: [u64; 6],
    /// 配置写盘防抖：每次编辑自增，只有最新一次定时器会真正落盘。
    config_save_generation: u64,
    config_save_dirty: bool,
    /// 落盘成功后要显示的状态栏文案；连续编辑时只保留最后一次的说法。
    config_save_message: Option<SharedString>,
    pub(crate) config: Config,
    titlebar: TitlebarAppearance,
    /// 信息页整页滚动位置：最小窗口下固定内容加表格最小高度会超出可视区。
    pub(crate) info_scroll: ScrollHandle,
    /// 设置页右栏的滚动位置与当前选中节：窗口最小 600 × 400 时几节设置会超出高度。
    pub(crate) settings_sections: SectionScroll,
    _subscriptions: Vec<Subscription>,
}

impl AppView {
    pub fn new(
        mode: ThemeMode,
        primary: Option<u32>,
        forced: bool,
        palette: Palette,
        config: Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let weak = cx.entity().downgrade();
        // 关窗前先给后台任务发取消信号；真正的子进程由 Job Object 兜底清掉。
        {
            let weak = weak.clone();
            window.on_window_should_close(cx, move |_window, cx| {
                weak.update(cx, |this, cx| this.cancel_running_jobs(cx))
                    .ok();
                true
            });
        }
        let page = Page::from_env().unwrap_or(Page::Info);
        // 截图核对用：跳过点击那一步，但走的还是按钮同一个窗口层调用。
        let pinned = startup_pinned(window);

        let bin_dir = config.bin_dir();
        let ffmpeg = ToolField::new(
            Tool::Ffmpeg,
            config.ffmpeg.as_deref(),
            weak.clone(),
            &bin_dir,
            window,
            cx,
        );
        let ffprobe = ToolField::new(
            Tool::Ffprobe,
            config.ffprobe.as_deref(),
            weak.clone(),
            &bin_dir,
            window,
            cx,
        );
        let mediainfo = ToolField::new(
            Tool::Mediainfo,
            config.mediainfo.as_deref(),
            weak.clone(),
            &bin_dir,
            window,
            cx,
        );
        let whisper = ToolField::new(
            Tool::Whisper,
            config.whisper_server.as_deref(),
            weak.clone(),
            &bin_dir,
            window,
            cx,
        );
        let ytdlp = ToolField::new(
            Tool::Ytdlp,
            config.ytdlp.as_deref(),
            weak.clone(),
            &bin_dir,
            window,
            cx,
        );
        let node = ToolField::new(
            Tool::Node,
            config.node.as_deref(),
            weak.clone(),
            &bin_dir,
            window,
            cx,
        );

        let nav = {
            let weak = weak.clone();
            cx.new(|cx| {
                GradientSegmented::new(cx, Page::ALL)
                    .selected(page.index())
                    .on_select(move |index, _window, cx| {
                        weak.update(cx, |this, cx| this.select_page(index, cx)).ok();
                    })
            })
        };
        let mode_switch = {
            let weak = weak.clone();
            cx.new(|cx| {
                GradientSegmented::new(cx, ["浅色", "深色"])
                    .selected(theme::mode_index(mode))
                    .on_select(move |index, window, cx| {
                        weak.update(cx, |this, cx| this.select_mode(index, window, cx))
                            .ok();
                    })
            })
        };

        // 顶栏的置顶开关：按下后改窗口层级，状态栏回报结果。
        let pin = {
            let weak = weak.clone();
            cx.new(move |_| {
                IconToggle::pin(pinned, move |pinned, window, cx| {
                    let applied = crate::platform::set_always_on_top(window, pinned);
                    let message = match (applied, pinned) {
                        (false, _) => "窗口置顶失败：系统未接受请求",
                        (true, true) => "窗口已置顶",
                        (true, false) => "已取消置顶",
                    };
                    weak.update(cx, |this, cx| this.set_status(message, cx))
                        .ok();
                    applied
                })
            })
        };

        // 顶栏的导航栏折叠开关：只改三页的左侧导航，信息页没有导航，所以那里禁用。
        let nav_toggle = {
            let weak = weak.clone();
            let disabled = page == Page::Info;
            cx.new(move |cx| {
                let mut toggle = IconToggle::nav(false, move |collapsed, _window, cx| {
                    let message = if collapsed {
                        "已隐藏左侧导航栏"
                    } else {
                        "已恢复左侧导航栏"
                    };
                    weak.update(cx, |this, cx| this.set_status(message, cx))
                        .ok();
                    true
                });
                toggle.set_disabled(disabled, cx);
                toggle
            })
        };

        let info_pick = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("选择文件")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.pick_info_files(cx)).ok();
                    })
            })
        };
        let copy_all = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .primary()
                    .label("全部复制")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.copy_all_tags(cx)).ok();
                    })
            })
        };
        let clear_all = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("清空列表")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.clear_entries(cx)).ok();
                    })
            })
        };
        let undo = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("撤销操作")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.undo_last(cx)).ok();
                    })
            })
        };

        let column_widths = Rc::new(RefCell::new(Vec::new()));
        let table = cx.new(|cx| {
            TableState::new(
                EntriesTable::new(weak.clone(), column_widths.clone()),
                window,
                cx,
            )
            .row_selectable(true)
            .col_selectable(false)
            .sortable(true)
            .col_resizable(true)
            .col_movable(false)
        });

        // 下拉菜单的宽度按当前窗口三等分；页面每次渲染还会按实际宽度再同步一次。
        let download_width = crate::pages::equal_column_width(window, true, 3, 8.);
        let three_column_width = crate::pages::equal_column_width(window, true, 3, 12.);

        // —— 下载页 ——
        let download_action = cx.new(|_| {
            GradientSelect::new(download_width, DownloadAction::LABELS)
                .selected(DownloadAction::DEFAULT_INDEX)
        });
        let download_quality =
            cx.new(|_| GradientSelect::new(download_width, DownloadQuality::LABELS).selected(0));
        let download_url =
            cleanable_text_field(cx, window, "", "例如 https://www.bilibili.com/video/BV...");
        let download_cookies = text_field(cx, window, "", "可留空", false);
        let download_cookies_browse = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("浏览")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.browse_cookies(cx)).ok();
                    })
            })
        };
        let download_paste = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("粘贴")
                    .on_click(move |_, window, cx| {
                        weak.update(cx, |this, cx| this.paste_link(window, cx)).ok();
                    })
            })
        };
        let download_start = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .primary()
                    .label("开始")
                    .on_click(move |_, window, cx| {
                        weak.update(cx, |this, cx| this.start_download(window, cx))
                            .ok();
                    })
            })
        };
        let download_start_disabled =
            cx.new(|_| GradientButton::new().primary().label("开始").disabled(true));
        let download_reset = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("重置")
                    .on_click(move |_, window, cx| {
                        weak.update(cx, |this, cx| this.reset_download_form(window, cx))
                            .ok();
                    })
            })
        };
        let download_terminate = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("终止")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.terminate_download(cx)).ok();
                    })
            })
        };
        let download_terminate_disabled =
            cx.new(|_| GradientButton::new().label("终止").disabled(true));
        let download_progress = cx.new(|_| ThemeProgress::new());
        let download_table = cx.new(|cx| {
            TableState::new(DownloadsTable::new(weak.clone()), window, cx)
                .row_selectable(true)
                .col_selectable(false)
                .sortable(true)
                .col_resizable(true)
                .col_movable(false)
        });
        download_table.update(cx, |table, cx| {
            table
                .delegate_mut()
                .set_rows(download::load_records(&config.downloads_index()));
            table.refresh(cx);
        });

        // —— 转换页 ——
        let first_preset = convert::preset(0);
        let convert_preset_select = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientSelect::new(three_column_width, convert::PRESET_LABELS)
                    .selected(0)
                    .on_select(move |index, _, cx| {
                        weak.update(cx, |this, cx| this.set_convert_preset(index, cx))
                            .ok();
                    })
            })
        };
        let convert_speed_select = cx.new(|_| {
            GradientSelect::new(three_column_width, first_preset.speeds.iter().copied())
                .selected(first_preset.speed_default)
        });
        let convert_pix_fmt_select = cx.new(|_| {
            GradientSelect::new(
                three_column_width,
                first_preset.pix_fmt_labels.iter().copied(),
            )
            .selected(first_preset.pix_fmt_default)
        });
        let convert_audio_select =
            cx.new(|_| GradientSelect::new(three_column_width, convert::AUDIO_LABELS).selected(0));
        let crf_default = first_preset.crf_default.to_string();
        let convert_crf = text_field(cx, window, &crf_default, "例如 30", false);
        let convert_audio_bitrate = text_field(cx, window, "128k", "例如 128k", false);
        let output_default = config.convert_dir().display().to_string();
        let convert_output = text_field(cx, window, &output_default, "选择输出目录", false);
        let convert_dir = text_field(
            cx,
            window,
            &config.convert_dir().display().to_string(),
            "默认与下载保存目录相同",
            false,
        );
        let convert_dir_browse = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("浏览")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.browse_convert_dir(cx)).ok();
                    })
            })
        };
        // 标签是 text_sm，但复选框方框 16px；实测 200% 缩放下 1px 上抬会让文字偏高，
        // 0.25px 时墨迹中心与方框中心基本重合。
        let checkbox_nudge = TextNudge {
            label: px(0.25),
            small: px(0.25),
        };
        let convert_to_source = {
            let weak = weak.clone();
            cx.new(|cx| {
                ChoiceCheckbox::new(cx)
                    .label("输出到源目录")
                    .text_nudge(checkbox_nudge)
                    .on_change(move |checked, cx| {
                        let weak = weak.clone();
                        cx.spawn(async move |_, cx| {
                            weak.update_in(cx, |this, window, cx| {
                                this.toggle_convert_source(checked, window, cx);
                            })
                            .ok();
                        })
                        .detach();
                    })
            })
        };
        let convert_to_source_disabled = cx.new(|cx| {
            ChoiceCheckbox::new(cx)
                .label("输出到源目录")
                .text_nudge(checkbox_nudge)
                .disabled(true)
        });
        let convert_browse = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("浏览")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.browse_convert_output(cx))
                            .ok();
                    })
            })
        };
        let convert_browse_disabled =
            cx.new(|_| GradientButton::new().label("浏览").disabled(true));
        let convert_open = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("打开")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.open_convert_output(cx))
                            .ok();
                    })
            })
        };
        let convert_pick = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("选择文件")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.pick_convert_files(cx)).ok();
                    })
            })
        };
        let convert_start = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .primary()
                    .label("开始")
                    .on_click(move |_, window, cx| {
                        weak.update(cx, |this, cx| this.start_convert(window, cx))
                            .ok();
                    })
            })
        };
        let convert_start_disabled =
            cx.new(|_| GradientButton::new().primary().label("开始").disabled(true));
        let convert_pause = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("暂停")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.pause_convert(cx)).ok();
                    })
            })
        };
        let convert_pause_disabled = cx.new(|_| GradientButton::new().label("暂停").disabled(true));
        let convert_abort = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("中止")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.abort_convert(cx)).ok();
                    })
            })
        };
        let convert_abort_disabled = cx.new(|_| GradientButton::new().label("中止").disabled(true));
        let convert_table = cx.new(|cx| {
            TableState::new(ConvertTable::new(weak.clone()), window, cx)
                .row_selectable(true)
                .col_selectable(false)
                .col_resizable(true)
                .col_movable(false)
        });

        // —— 设置页新增控件 ——
        let whisper_model_select = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientSelect::new(three_column_width, WHISPER_MODELS)
                    .selected(config.whisper.model_index())
                    .on_select(move |index, _, cx| {
                        weak.update(cx, |this, cx| {
                            this.set_whisper_index(WhisperChoice::Model, index, cx)
                        })
                        .ok();
                    })
            })
        };
        let whisper_language_select = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientSelect::new(three_column_width, WHISPER_LANGUAGES)
                    .selected(config.whisper.language_index())
                    .on_select(move |index, _, cx| {
                        weak.update(cx, |this, cx| {
                            this.set_whisper_index(WhisperChoice::Language, index, cx)
                        })
                        .ok();
                    })
            })
        };
        let whisper_device_select = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientSelect::new(three_column_width, WHISPER_DEVICES)
                    .selected(config.whisper.device_index())
                    .on_select(move |index, _, cx| {
                        weak.update(cx, |this, cx| {
                            this.set_whisper_index(WhisperChoice::Device, index, cx)
                        })
                        .ok();
                    })
            })
        };
        let downloads_dir = text_field(
            cx,
            window,
            &config.downloads_dir().display().to_string(),
            "默认目录在用户下载文件夹下",
            false,
        );
        let downloads_dir_browse = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("浏览")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.browse_downloads_dir(cx))
                            .ok();
                    })
            })
        };
        // 配置目录只读展示：路径由启动参数决定，输入框禁用，「打开」直接开这一层。
        let config_dir_field = text_field(cx, window, &display_path(&config.dir), "", false);
        config_dir_field.update(cx, |field, cx| field.set_disabled(true, cx));
        let config_dir_open = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("打开")
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| this.open_config_dir(cx)).ok();
                    })
            })
        };
        let ai_base_url = text_field(
            cx,
            window,
            &config.ai.base_url,
            "例如 https://api.deepseek.com 或 https://api.openai.com/v1",
            false,
        );
        let ai_key = text_field(cx, window, &config.ai.api_key, "填写 API Key", true);
        let ai_model = text_field(cx, window, &config.ai.model, "例如 deepseek-chat", false);
        let ai_prompt = text_area(cx, window, &config.ai.prompt, "总结用的系统提示词");

        let ai_fields: [(&'static str, Entity<DoubleBorderInput>); 3] = [
            ("base_url", ai_base_url.clone()),
            ("api_key", ai_key.clone()),
            ("model", ai_model.clone()),
        ];

        let mut subscriptions = Vec::new();
        for (tool, input) in [
            (Tool::Ffmpeg, ffmpeg.input(cx)),
            (Tool::Ffprobe, ffprobe.input(cx)),
            (Tool::Mediainfo, mediainfo.input(cx)),
            (Tool::Whisper, whisper.input(cx)),
            (Tool::Ytdlp, ytdlp.input(cx)),
            (Tool::Node, node.input(cx)),
        ] {
            subscriptions.push(cx.subscribe(
                &input,
                move |this, state: Entity<InputState>, event: &InputEvent, cx| {
                    if !matches!(event, InputEvent::Change) || this.suppress_tool_change {
                        return;
                    }
                    let text = state.read(cx).value().to_string();
                    this.on_tool_edited(tool, text, cx);
                },
            ));
        }

        // 设置页的 AI 四件套：任一变化就写回配置。提示词是多行输入，单独订阅。
        for (key, field) in &ai_fields {
            let key: &'static str = key;
            let input = field_input(field, cx);
            subscriptions.push(cx.subscribe(
                &input,
                move |this, state: Entity<InputState>, event: &InputEvent, cx| {
                    if !matches!(event, InputEvent::Change) {
                        return;
                    }
                    let text = state.read(cx).value().to_string();
                    this.on_ai_field_edited(key, text, cx);
                },
            ));
        }
        {
            let state = match ai_prompt.read(cx).field() {
                DoubleBorderField::Textarea(state) => state.clone(),
                DoubleBorderField::Input(_) => unreachable!("提示词是多行输入框"),
            };
            subscriptions.push(cx.subscribe(
                &state,
                move |this, state: Entity<TextareaState>, event: &InputEvent, cx| {
                    if !matches!(event, InputEvent::Change) {
                        return;
                    }
                    let text = state.read(cx).value().to_string();
                    this.on_ai_field_edited("prompt", text, cx);
                },
            ));
        }
        {
            let input = field_input(&downloads_dir, cx);
            subscriptions.push(cx.subscribe(
                &input,
                move |this, state: Entity<InputState>, event: &InputEvent, cx| {
                    if !matches!(event, InputEvent::Change) {
                        return;
                    }
                    let text = state.read(cx).value().to_string();
                    this.on_downloads_dir_edited(text, cx);
                },
            ));
        }
        {
            let input = field_input(&convert_dir, cx);
            subscriptions.push(cx.subscribe(
                &input,
                move |this, state: Entity<InputState>, event: &InputEvent, cx| {
                    if !matches!(event, InputEvent::Change) {
                        return;
                    }
                    let text = state.read(cx).value().to_string();
                    this.on_convert_dir_edited(text, cx);
                },
            ));
        }

        // 列宽变化由表格事件回传；存进共享数组，刷新重建列定义时原样写回。
        {
            let widths = column_widths.clone();
            subscriptions.push(cx.subscribe(&table, move |_, _, event: &TableEvent, _| {
                if let TableEvent::ColumnWidthsChanged(changed) = event {
                    *widths.borrow_mut() = changed.clone();
                }
            }));
        }

        // 跟随系统深浅色：手动选过之后不再跟随。
        let weak_for_appearance = weak.clone();
        subscriptions.push(window.observe_window_appearance(move |window, cx| {
            let appearance = window.appearance();
            weak_for_appearance
                .update(cx, |this, cx| this.on_system_appearance(appearance, cx))
                .ok();
        }));

        // 窗口失焦时把攒着的配置落盘：用户切走程序也算「停手」，不必等关窗。
        subscriptions.push(
            cx.observe_window_activation(window, move |this, window, cx| {
                if !window.is_window_active() {
                    this.flush_config_save(cx);
                }
            }),
        );

        Self {
            page,
            palette,
            mode,
            primary,
            mode_override: forced,
            nav,
            mode_switch,
            pin,
            nav_toggle,
            info_pick,
            copy_all,
            clear_all,
            undo,
            table,
            pending: 0,
            status: SharedString::from("就绪"),
            ffmpeg,
            ffprobe,
            mediainfo,
            whisper,
            ytdlp,
            node,
            download_url,
            download_cookies,
            download_cookies_browse,
            download_paste,
            download_action,
            download_quality,
            download_start,
            download_start_disabled,
            download_reset,
            download_terminate,
            download_terminate_disabled,
            download_table,
            download_sections: SectionScroll::default(),
            download_phase: Phase::Idle,
            download_progress,
            download_progress_visible: false,
            download_job: None,
            download_job_counter: 0,
            download_control: None,
            download_cancelled: false,
            download_task: "",
            download_detail: SharedString::default(),
            download_summary: SharedString::default(),
            whisper_service: Arc::new(WhisperService::new()),
            convert_preset_select,
            convert_speed_select,
            convert_pix_fmt_select,
            convert_audio_select,
            convert_preset: 0,
            convert_crf,
            convert_audio_bitrate,
            convert_output,
            convert_dir,
            convert_dir_browse,
            convert_output_kept: String::new(),
            convert_source_mode: false,
            convert_to_source,
            convert_to_source_disabled,
            convert_browse,
            convert_browse_disabled,
            convert_open,
            convert_pick,
            convert_start,
            convert_start_disabled,
            convert_pause,
            convert_pause_disabled,
            convert_abort,
            convert_abort_disabled,
            convert_table,
            convert_sections: SectionScroll::default(),
            convert_echo: SharedString::default(),
            convert_echo_revision: 0,
            convert_row_revision: 0,
            convert_pending: 0,
            convert_running: false,
            convert_pausing: false,
            convert_job_counter: 0,
            convert_active_job: None,
            convert_cancel: None,
            convert_pause_signal: None,
            whisper_model_select,
            whisper_language_select,
            whisper_device_select,
            downloads_dir,
            downloads_dir_browse,
            config_dir_field,
            config_dir_open,
            ai_base_url,
            ai_key,
            ai_model,
            ai_prompt,
            suppress_tool_change: false,
            tool_generations: [0; 6],
            config_save_generation: 0,
            config_save_dirty: false,
            config_save_message: None,
            config,
            titlebar: TitlebarAppearance::default(),
            info_scroll: ScrollHandle::new(),
            settings_sections: SectionScroll::default(),
            _subscriptions: subscriptions,
        }
    }

    /// 窗口关闭：通知正在跑的任务收尾，别让 ffmpeg / Whisper 继续写盘。
    fn cancel_running_jobs(&mut self, cx: &mut Context<Self>) {
        if let Some(control) = &self.download_control {
            control.cancel();
        }
        if let Some(cancel) = &self.convert_cancel {
            cancel.store(true, Ordering::SeqCst);
        }
        // 转换线程在文件边界上检查 pause，先置位让它别开始下一个文件。
        if let Some(pause) = &self.convert_pause_signal {
            pause.store(true, Ordering::SeqCst);
        }
        crate::logger::info("窗口关闭：已通知后台任务停止");
        self.set_status("正在退出，已通知后台任务停止", cx);
        // 关窗是最后一次落盘机会：攒着的编辑不能因为没等防抖计时就丢。
        self.flush_config_save(cx);
    }

    pub(crate) fn select_page(&mut self, index: usize, cx: &mut Context<Self>) {
        self.page = Page::from_index(index);
        // 信息页没有左侧导航，折叠开关在那里禁用。
        let disabled = self.page == Page::Info;
        self.nav_toggle
            .update(cx, |toggle, cx| toggle.set_disabled(disabled, cx));
        cx.notify();
    }

    /// 「下载 / 转换 / 设置」三页的左侧导航栏是否被顶栏开关收起。
    pub(crate) fn nav_collapsed(&self, cx: &App) -> bool {
        self.nav_toggle.read(cx).is_on()
    }

    fn select_mode(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let mode = if index == 0 {
            ThemeMode::Light
        } else {
            ThemeMode::Dark
        };
        self.mode_override = true;
        if self.mode != mode {
            self.mode = mode;
            self.palette = theme::apply_mode(mode, self.primary, cx);
        }
        // 系统主题变化时 GPUI 会把非客户区改回系统色，这里每帧对齐一次。
        self.titlebar.sync(window, mode.is_dark());
        cx.notify();
    }

    fn on_system_appearance(&mut self, appearance: WindowAppearance, cx: &mut Context<Self>) {
        if self.mode_override {
            return;
        }
        let mode = ThemeMode::from(appearance);
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.palette = theme::apply_mode(mode, self.primary, cx);
        let index = theme::mode_index(mode);
        self.mode_switch
            .update(cx, |switch, cx| switch.set_selected(index, cx));
        cx.notify();
    }

    pub(crate) fn analysis_tools(&self) -> AnalyzeTools {
        AnalyzeTools {
            ffprobe: self.ffprobe.resolved.clone(),
            mediainfo: self.mediainfo.resolved.clone(),
        }
    }

    pub(crate) fn set_status(&mut self, status: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.status = status.into();
        cx.notify();
    }

    /// 记下「配置要落盘」，等用户停手 400 毫秒再写一次。
    ///
    /// 连续输入时每次编辑都会自增代数并起一个定时器，但只有最新那个在醒来时
    /// 代数仍然匹配，于是只写一次盘；状态栏文案也跟着推迟到写盘之后。
    pub(crate) fn schedule_config_save(
        &mut self,
        message: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.config_save_dirty = true;
        self.config_save_message = Some(message.into());
        self.config_save_generation = self.config_save_generation.wrapping_add(1);
        let generation = self.config_save_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONFIG_SAVE_DELAY).await;
            this.update(cx, |this, cx| {
                if this.config_save_generation == generation {
                    this.flush_config_save(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// 离散操作 (下拉菜单、浏览按钮) 立即写盘，同时把攒着的文本编辑一起落盘。
    pub(crate) fn save_config_now(
        &mut self,
        message: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.config_save_dirty = true;
        self.config_save_message = Some(message.into());
        self.flush_config_save(cx);
    }

    /// 立即写盘；没有待写改动时什么都不做，避免重复提示。
    fn flush_config_save(&mut self, cx: &mut Context<Self>) {
        if !self.config_save_dirty {
            return;
        }
        self.config_save_dirty = false;
        match self.config.save() {
            Ok(()) => {
                if let Some(message) = self.config_save_message.take() {
                    self.set_status(message, cx);
                }
            }
            Err(error) => {
                self.config_save_message = None;
                crate::logger::error(format!("配置保存失败：{error}"));
                self.set_status(format!("设置保存失败：{error}"), cx);
            }
        }
    }

    pub(crate) fn finish_analysis(
        &mut self,
        file_name: String,
        result: Result<MediaEntry, String>,
        cx: &mut Context<Self>,
    ) {
        self.pending = self.pending.saturating_sub(1);
        match result {
            Ok(entry) => {
                let name = entry.file_name.clone();
                self.table.update(cx, |table, cx| {
                    table.delegate_mut().push(entry);
                    table.refresh(cx);
                    cx.notify();
                });
                let count = self.table.read(cx).delegate().len();
                if self.pending > 0 {
                    self.set_status(
                        format!("已添加 {name}，仍在分析剩余 {} 个文件…", self.pending),
                        cx,
                    );
                } else {
                    self.set_status(format!("已添加 {name}，共 {count} 条"), cx);
                }
            }
            Err(message) => {
                self.set_status(format!("分析 {file_name} 失败：{message}"), cx);
            }
        }
    }

    pub(crate) fn remove_entry(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let removed = self.table.update(cx, |table, cx| {
            let entry = table.delegate_mut().remove(row_ix);
            table.refresh(cx);
            cx.notify();
            entry
        });
        if let Some(entry) = removed {
            self.set_status(format!("已删除 {}", entry.file_name), cx);
        }
    }

    /// 把当前表格里的信息标签去重后写进剪贴板，一行一条。
    pub(crate) fn copy_all_tags(&mut self, cx: &mut Context<Self>) {
        let (total, tags) = {
            let table = self.table.read(cx);
            let delegate = table.delegate();
            (delegate.len(), delegate.unique_tags())
        };
        if tags.is_empty() {
            self.set_status("列表为空，没有可复制的内容", cx);
            return;
        }

        let unique = tags.len();
        cx.write_to_clipboard(ClipboardItem::new_string(tags.join("\n")));
        if unique == total {
            self.set_status(format!("已复制 {unique} 条信息标签"), cx);
        } else {
            self.set_status(
                format!(
                    "已复制 {unique} 条信息标签，已去除 {} 条重复",
                    total - unique
                ),
                cx,
            );
        }
    }

    /// 清空表格并回显移除的行数。
    pub(crate) fn clear_entries(&mut self, cx: &mut Context<Self>) {
        let removed = self.table.update(cx, |table, cx| {
            let removed = table.delegate_mut().clear();
            table.refresh(cx);
            cx.notify();
            removed
        });
        if removed == 0 {
            self.set_status("列表已经是空的", cx);
        } else {
            self.set_status(format!("已清空列表，共移除 {removed} 条"), cx);
        }
    }

    /// 撤销上一次删除或清空，结果回显到状态栏。
    pub(crate) fn undo_last(&mut self, cx: &mut Context<Self>) {
        let message = self.table.update(cx, |table, cx| {
            let message = table.delegate_mut().undo();
            if message.is_some() {
                table.refresh(cx);
                cx.notify();
            }
            message
        });
        match message {
            Some(message) => self.set_status(message, cx),
            None => self.set_status("没有可撤销的操作", cx),
        }
    }

    /// 把某一行的信息标签写进剪贴板，并把结果回显到状态栏。
    pub(crate) fn copy_entry(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        let tag = self
            .table
            .read(cx)
            .delegate()
            .entries
            .get(row_ix)
            .map(|entry| entry.tag.clone());
        let Some(tag) = tag else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(tag.clone()));
        self.set_status(format!("已复制信息标签：{tag}"), cx);
    }

    fn tool_field(&self, tool: Tool) -> &ToolField {
        match tool {
            Tool::Ffmpeg => &self.ffmpeg,
            Tool::Ffprobe => &self.ffprobe,
            Tool::Mediainfo => &self.mediainfo,
            Tool::Whisper => &self.whisper,
            Tool::Ytdlp => &self.ytdlp,
            Tool::Node => &self.node,
        }
    }

    fn tool_field_mut(&mut self, tool: Tool) -> &mut ToolField {
        match tool {
            Tool::Ffmpeg => &mut self.ffmpeg,
            Tool::Ffprobe => &mut self.ffprobe,
            Tool::Mediainfo => &mut self.mediainfo,
            Tool::Whisper => &mut self.whisper,
            Tool::Ytdlp => &mut self.ytdlp,
            Tool::Node => &mut self.node,
        }
    }

    /// 程序写输入框：置位抑制标志，避免这次写入被当成用户编辑。
    ///
    /// 同时推进解析代数：还在等防抖的旧解析结果醒来时会被丢弃，不会覆盖这里的结果。
    fn write_tool_text(
        &mut self,
        tool: Tool,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.bump_tool_generation(tool);
        self.suppress_tool_change = true;
        let input = self.tool_field(tool).input(cx);
        input.update(cx, |state, cx| state.set_value(text, window, cx));
        self.suppress_tool_change = false;
    }

    /// 推进某个工具的解析代数，返回这一次的编号。
    fn bump_tool_generation(&mut self, tool: Tool) -> u64 {
        let generation = &mut self.tool_generations[tool.index()];
        *generation = generation.wrapping_add(1);
        *generation
    }

    /// 工具路径的编辑：只更新文本与配置字段，停手 300 毫秒后再去后台扫 PATH。
    fn on_tool_edited(&mut self, tool: Tool, text: String, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        let stored = if text.is_empty() {
            None
        } else {
            Some(text.clone())
        };
        match tool {
            Tool::Ffmpeg => self.config.ffmpeg = stored,
            Tool::Ffprobe => self.config.ffprobe = stored,
            Tool::Mediainfo => self.config.mediainfo = stored,
            Tool::Whisper => self.config.whisper_server = stored,
            Tool::Ytdlp => self.config.ytdlp = stored,
            Tool::Node => self.config.node = stored,
        }
        // 先把文本标成待落盘：解析还没跑完就失焦 / 关窗，配置也不会丢。
        self.config_save_dirty = true;

        let generation = self.bump_tool_generation(tool);
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOOL_RESOLVE_DELAY).await;
            let query = text.clone();
            let resolved = cx
                .background_spawn(async move {
                    if query.is_empty() {
                        tools::detect(tool)
                    } else {
                        tools::resolve_user_path(&query)
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if this.tool_generations[tool.index()] != generation {
                    return;
                }
                this.apply_tool_resolution(tool, resolved, cx);
            })
            .ok();
        })
        .detach();
    }

    /// 后台解析完成：更新实际生效的路径，写盘并在状态栏提示一次。
    fn apply_tool_resolution(
        &mut self,
        tool: Tool,
        resolved: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.tool_field_mut(tool).resolved = resolved;
        let message = match self.tool_field(tool).resolved.as_ref() {
            Some(path) => format!("{} 路径：{}", tool.label(), display_path(path)),
            None => format!("未找到 {}，请手动指定可执行文件", tool.label()),
        };
        self.schedule_config_save(message, cx);
    }

    fn auto_tool(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        let detected = tools::detect(tool);
        let text = detected
            .as_ref()
            .map(|path| display_path(path))
            .unwrap_or_default();
        {
            let field = self.tool_field_mut(tool);
            field.resolved = detected.clone();
        }
        match tool {
            Tool::Ffmpeg => self.config.ffmpeg = None,
            Tool::Ffprobe => self.config.ffprobe = None,
            Tool::Mediainfo => self.config.mediainfo = None,
            Tool::Whisper => self.config.whisper_server = None,
            Tool::Ytdlp => self.config.ytdlp = None,
            Tool::Node => self.config.node = None,
        }
        self.write_tool_text(tool, text, window, cx);

        let message = match &detected {
            Some(path) => format!("已重新检测 {}：{}", tool.label(), display_path(path)),
            None => format!("未找到 {}，请点击「浏览」手动指定", tool.label()),
        };
        self.save_config_now(message, cx);
    }

    fn browse_tool(&mut self, tool: Tool, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(SharedString::from(format!(
                "选择 {} 可执行文件",
                tool.label()
            ))),
        };
        let receiver = cx.prompt_for_paths(options);
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(path) = paths.into_iter().next()
            {
                this.update_in(cx, |this, window, cx| {
                    this.apply_manual_path(tool, path, window, cx);
                })
                .ok();
            }
        })
        .detach();
    }

    fn apply_manual_path(
        &mut self,
        tool: Tool,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = display_path(&path);
        {
            let field = self.tool_field_mut(tool);
            field.resolved = Some(path);
        }
        match tool {
            Tool::Ffmpeg => self.config.ffmpeg = Some(text.clone()),
            Tool::Ffprobe => self.config.ffprobe = Some(text.clone()),
            Tool::Mediainfo => self.config.mediainfo = Some(text.clone()),
            Tool::Whisper => self.config.whisper_server = Some(text.clone()),
            Tool::Ytdlp => self.config.ytdlp = Some(text.clone()),
            Tool::Node => self.config.node = Some(text.clone()),
        }
        self.write_tool_text(tool, text.clone(), window, cx);
        self.save_config_now(format!("{} 已设为 {text}", tool.label()), cx);
    }

    fn top_bar(&self) -> AnyElement {
        let palette = self.palette;
        div()
            .h(px(TOP_BAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .px(px(16.))
            .border_b_1()
            .border_color(palette.border)
            .child(
                // 导航栏折叠开关紧贴页面导航组的右侧；两组之间与右侧按钮组同样留 8px。
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.))
                    .child(self.nav.clone())
                    .child(self.nav_toggle.clone()),
            )
            .child(
                // 置顶开关紧贴「浅色 | 深色」的左侧：两枚按钮同尺寸，互换时位置不动。
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.))
                    .child(self.pin.clone())
                    .child(self.mode_switch.clone()),
            )
            .into_any_element()
    }

    fn status_bar(&self, cx: &App) -> AnyElement {
        let palette = self.palette;
        // 状态栏的条数跟着当前页走：下载页报记录数，转换页报待转换文件数，
        // 其它页报分析结果数。
        let count = match self.page {
            Page::Download => self.download_table.read(cx).delegate().rows().len(),
            Page::Convert => self.convert_table.read(cx).delegate().len(),
            _ => self.table.read(cx).delegate().len(),
        };
        div()
            .h(px(STATUS_BAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .px(px(16.))
            .text_xs()
            .text_color(palette.status_text)
            .border_t_1()
            .border_color(palette.border)
            .child(div().truncate().child(self.status.clone()))
            .child(
                div()
                    .flex_shrink_0()
                    .ml(px(12.))
                    .child(format!("共 {count} 条")),
            )
            .into_any_element()
    }
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 系统主题一变，GPUI 会把非客户区改回系统那一套，所以每帧对齐一次 (带缓存)。
        self.titlebar.sync(window, self.mode.is_dark());

        let palette = self.palette;
        let content = match self.page {
            Page::Info => self.info_page(window, cx),
            Page::Settings => self.settings_page(window, cx),
            Page::Download => self.download_page(window, cx),
            Page::Convert => self.convert_page(window, cx),
        };

        v_flex()
            .size_full()
            // 挂着材质时根表面留透明，顶栏与状态栏透出材质；内容区自己铺不透明底。
            .when(!crate::platform::mica_active(), |this| {
                this.bg(palette.panel)
            })
            .child(self.top_bar())
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .bg(palette.body)
                    .child(content),
            )
            .child(self.status_bar(cx))
    }
}

fn display_path(path: &Path) -> String {
    path.display().to_string()
}

pub(crate) fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string())
}
