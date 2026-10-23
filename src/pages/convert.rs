//! 转换界面：左侧「转换导航」+ 右侧四节主体 (输入视频 / 转换预设 / 输出选项 / 命令回显)。
//!
//! 拖入视频后就地探测内封字幕与时长，每行一个「字幕」下拉菜单；表格里的进度、速度与
//! 剩余时间由后台线程写入共享状态，界面由 `ProgressSignal` 唤醒读快照。预设与 ffmpeg 参数口径
//! 参考 Batch-Encode，详见 [`crate::convert`]。

use crate::app::{AppView, display_name, field_input, field_text, text_field};
use crate::config::Config;
use crate::convert::{
    self, BatchPoll, BatchState, ConvertJob, ConvertParams, ConvertSession, ConvertStatus,
    RowState, SubtitleTrack,
};
use crate::pages::{
    BLOCK_GAP, BLOCK_GAP_FIRST, Nav, SectionScroll, equal_column_width, field_column, page_body,
    page_nav, section, track_column_widths,
};
use crate::session::LockExt as _;
use crate::theme::Palette;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Size, ThemeMode, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit_skeuomorph::{
    ChoiceCheckbox, DoubleBorderInput, GradientButton, GradientSelect, TextNudge, ThemeProgress,
};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// 导航条目与右栏四节一一对应，文案是同一套说法。
const NAV: Nav = Nav::new(
    "convert-nav",
    "转换导航",
    &["输入视频", "转换预设", "输出选项", "命令回显"],
);
/// 输入表格的固定高度。
const TABLE_HEIGHT: f32 = 300.;
/// 表格里每行字幕下拉菜单的宽度；列宽 160 扣掉左右各 8px 内边距后正好放得下。
const SUBTITLE_SELECT_WIDTH: f32 = 140.;
/// 字幕下拉菜单的选项：有软字幕时在最后追加「关闭」。
///
/// 选「关闭」时下标正好等于字幕数量，`subtitles.get(index)` 取不到，
/// 转换时就不会传 `-vf subtitles=...`。
fn subtitle_options(subtitles: &[SubtitleTrack]) -> Vec<SharedString> {
    let mut options: Vec<SharedString> = subtitles
        .iter()
        .map(|track| SharedString::from(track.label.clone()))
        .collect();
    if !options.is_empty() {
        options.push(SharedString::from("关闭"));
    }
    options
}

/// 新建一枚字幕下拉菜单；`selected` 是旧控件的选中项，越界时回到第一条。
fn new_subtitle_select(
    cx: &mut Context<AppView>,
    subtitles: &[SubtitleTrack],
    selected: Option<usize>,
    disabled: bool,
) -> Entity<GradientSelect> {
    let options = subtitle_options(subtitles);
    let has_subtitles = !subtitles.is_empty();
    let selected = selected.filter(|index| *index < options.len()).unwrap_or(0);
    cx.new(move |_| {
        let select = GradientSelect::new(px(SUBTITLE_SELECT_WIDTH), options)
            .with_size(Size::Small)
            .placeholder("无字幕")
            .disabled(disabled || !has_subtitles);
        if has_subtitles {
            select.selected(selected)
        } else {
            select
        }
    })
}

/// 表格里的一行：源文件、内封字幕与两处共享状态。
///
/// 字幕下拉菜单与进度状态都是逐行独立实体 / 结构，表格重绘时直接复用，
/// 不给每行再造一遍控件。
#[derive(Clone)]
pub(crate) struct ConvertRow {
    pub path: PathBuf,
    pub file_name: String,
    pub duration: Option<f64>,
    pub subtitles: Vec<SubtitleTrack>,
    pub subtitle_select: Entity<GradientSelect>,
    /// 逐行的进度条；用组件库的 ThemeProgress，小进度时的圆角由库兜底。
    pub progress: Entity<ThemeProgress>,
    pub state: Arc<Mutex<RowState>>,
}

/// 转换表格的委托：行数据在这里，右键菜单与字幕下拉菜单把动作送回外壳。
pub(crate) struct ConvertTable {
    pub(crate) rows: Vec<ConvertRow>,
    view: WeakEntity<AppView>,
    /// 用户拖出来的列宽；刷新重建列定义时写回。
    widths: Rc<RefCell<Vec<Pixels>>>,
}

impl ConvertTable {
    pub(crate) fn new(view: WeakEntity<AppView>, widths: Rc<RefCell<Vec<Pixels>>>) -> Self {
        Self {
            rows: Vec::new(),
            view,
            widths,
        }
    }

    pub(crate) fn rows(&self) -> &[ConvertRow] {
        &self.rows
    }

    pub(crate) fn push(&mut self, row: ConvertRow) {
        self.rows.push(row);
    }

    pub(crate) fn remove(&mut self, row_ix: usize) -> Option<ConvertRow> {
        if row_ix >= self.rows.len() {
            return None;
        }
        Some(self.rows.remove(row_ix))
    }

    pub(crate) fn len(&self) -> usize {
        self.rows.len()
    }

    /// 第一行视频所在的目录：勾选「输出到源目录」时用它填输入框。
    pub(crate) fn source_dir(&self) -> Option<PathBuf> {
        self.rows
            .first()
            .and_then(|row| row.path.parent().map(Path::to_path_buf))
    }
}

impl TableDelegate for ConvertTable {
    fn columns_count(&self, _: &App) -> usize {
        6
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let column = match col_ix {
            0 => Column::new("file_name", "文件名").width(px(184.)),
            1 => Column::new("subtitle", "字幕").width(px(160.)),
            2 => Column::new("status", "状态").width(px(110.)),
            3 => Column::new("progress", "进度").width(px(130.)),
            4 => Column::new("speed", "速度").width(px(80.)),
            _ => Column::new("remaining", "剩余时间").width(px(100.)),
        };
        // 用户拖过列宽就以拖出来的为准；表格刷新会重建列定义，不写回来宽度就会弹回默认。
        let column = match self.widths.borrow().get(col_ix).copied() {
            Some(width) => column.width(width),
            None => column,
        };
        column.resizable(true).movable(false)
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(row) = self.rows.get(row_ix) else {
            return div().into_any_element();
        };
        match col_ix {
            0 => div()
                .truncate()
                .child(row.file_name.clone())
                .into_any_element(),
            // 字幕下拉菜单是逐行独立实体：每行的选项来自各自视频的内封字幕。
            // 外面套一层整高、纵向居中的容器，避免控件贴着单元格上缘。
            1 => div()
                .h_full()
                .w_full()
                .flex()
                .items_center()
                .child(row.subtitle_select.clone())
                .into_any_element(),
            _ => {
                let state = row.state.lock_recovered().clone();
                match col_ix {
                    2 => status_cell(&state, cx),
                    3 => div()
                        .h_full()
                        .w_full()
                        .flex()
                        .items_center()
                        .child(row.progress.clone())
                        .into_any_element(),
                    4 => text_cell(if state.speed.is_empty() {
                        "—"
                    } else {
                        &state.speed
                    }),
                    _ => text_cell(if state.remaining.is_empty() {
                        "—"
                    } else {
                        &state.remaining
                    }),
                }
            }
        }
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(row) = self.rows.get(row_ix) else {
            return menu;
        };
        let path = row.path.clone();
        let path_for_remove = path.clone();
        let view = self.view.clone();
        let danger = cx.theme().danger;
        let running = self
            .view
            .upgrade()
            .map(|view| view.read(cx).convert.session.running())
            .unwrap_or(false);
        menu.item(PopupMenuItem::new("打开目录").on_click(move |_, _, cx| {
            cx.reveal_path(&path);
        }))
        .separator()
        .item(
            PopupMenuItem::element(move |_, cx| {
                // 菜单项的文字色写在自定义元素上，禁用时得自己换成弱前景色，
                // 否则外层菜单行的禁用色会被这里的 danger 覆盖。
                let color = if running {
                    cx.theme().muted_foreground
                } else {
                    danger
                };
                div().text_color(color).child("移除条目")
            })
            .disabled(running)
            .on_click(move |_, _, cx| {
                view.update(cx, |this, cx| {
                    // 菜单弹出后表格可能已经增删：按路径重新定位这一行。
                    if let Some(row_ix) = this.convert_row_of(&path_for_remove, cx) {
                        this.remove_convert_row(row_ix, cx);
                    }
                })
                .ok();
            }),
        )
    }

    fn render_empty(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .text_color(cx.theme().muted_foreground.opacity(0.6))
            .child(Icon::new(IconName::Inbox).size_12())
    }
}

/// 状态列：颜色按语义取成功 / 失败 / 警告 / 弱前景色。
fn status_cell(state: &RowState, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let color = match state.status {
        ConvertStatus::Done => theme.success,
        ConvertStatus::Failed => theme.danger,
        ConvertStatus::Cancelled | ConvertStatus::Skipped => theme.warning,
        ConvertStatus::Running => theme.foreground,
        ConvertStatus::Pending => theme.muted_foreground,
    };
    let label = state.status.label();
    div()
        .truncate()
        .text_color(color)
        .child(label)
        .into_any_element()
}

fn text_cell(text: &str) -> AnyElement {
    div().truncate().child(text.to_string()).into_any_element()
}

/// 转换页自己的控件、任务状态与滚动位置。
pub(crate) struct ConvertPageState {
    pub(crate) preset_select: Entity<GradientSelect>,
    pub(crate) speed_select: Entity<GradientSelect>,
    pub(crate) pix_fmt_select: Entity<GradientSelect>,
    pub(crate) audio_select: Entity<GradientSelect>,
    pub(crate) preset: usize,
    pub(crate) crf: Entity<DoubleBorderInput>,
    pub(crate) audio_bitrate: Entity<DoubleBorderInput>,
    pub(crate) output: Entity<DoubleBorderInput>,
    pub(crate) output_kept: String,
    pub(crate) source_mode: bool,
    pub(crate) to_source: Entity<ChoiceCheckbox>,
    pub(crate) to_source_disabled: Entity<ChoiceCheckbox>,
    pub(crate) browse: Entity<GradientButton>,
    pub(crate) browse_disabled: Entity<GradientButton>,
    pub(crate) open: Entity<GradientButton>,
    pub(crate) pick: Entity<GradientButton>,
    pub(crate) start: Entity<GradientButton>,
    pub(crate) start_disabled: Entity<GradientButton>,
    pub(crate) pause: Entity<GradientButton>,
    pub(crate) pause_disabled: Entity<GradientButton>,
    pub(crate) abort: Entity<GradientButton>,
    pub(crate) abort_disabled: Entity<GradientButton>,
    pub(crate) table: Entity<TableState<ConvertTable>>,
    pub(crate) sections: SectionScroll,
    pub(crate) echo: SharedString,
    pub(crate) echo_revision: u64,
    pub(crate) row_revision: u64,
    pub(crate) pending: usize,
    pub(crate) session: ConvertSession,
    pub(crate) cancel: Option<Arc<AtomicBool>>,
    pub(crate) pause_signal: Option<Arc<AtomicBool>>,
}

impl ConvertPageState {
    pub(crate) fn new(
        view: WeakEntity<AppView>,
        config: &Config,
        window: &mut Window,
        cx: &mut Context<AppView>,
    ) -> Self {
        let width = equal_column_width(window, true, 3, 12.);
        let first = convert::preset(0);
        let preset_select = {
            let view = view.clone();
            cx.new(|_| {
                GradientSelect::new(width, convert::PRESET_LABELS)
                    .selected(0)
                    .on_select(move |index, _, cx| {
                        view.update(cx, |this, cx| this.set_convert_preset(index, cx))
                            .ok();
                    })
            })
        };
        let speed_select = cx.new(|_| {
            GradientSelect::new(width, first.speeds.iter().copied()).selected(first.speed_default)
        });
        let pix_fmt_select = cx.new(|_| {
            GradientSelect::new(width, first.pix_fmt_labels.iter().copied())
                .selected(first.pix_fmt_default)
        });
        let audio_select =
            cx.new(|_| GradientSelect::new(width, convert::AUDIO_LABELS).selected(0));
        let crf = text_field(cx, window, &first.crf_default.to_string(), "例如 30", false);
        let audio_bitrate = text_field(cx, window, "128k", "例如 128k", false);
        let output = text_field(
            cx,
            window,
            &config.convert_dir().display().to_string(),
            "选择输出目录",
            false,
        );
        let checkbox_nudge = TextNudge {
            label: px(0.25),
            small: px(0.25),
        };
        let to_source = {
            let view = view.clone();
            cx.new(|cx| {
                ChoiceCheckbox::new(cx)
                    .label("输出到源目录")
                    .text_nudge(checkbox_nudge)
                    .on_change(move |checked, cx| {
                        let view = view.clone();
                        cx.spawn(async move |_, cx| {
                            view.update_in(cx, |this, window, cx| {
                                this.toggle_convert_source(checked, window, cx);
                            })
                            .ok();
                        })
                        .detach();
                    })
            })
        };
        let to_source_disabled = cx.new(|cx| {
            ChoiceCheckbox::new(cx)
                .label("输出到源目录")
                .text_nudge(checkbox_nudge)
                .disabled(true)
        });
        let browse = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("浏览")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.browse_convert_output(cx))
                            .ok();
                    })
            })
        };
        let browse_disabled = cx.new(|_| GradientButton::new().label("浏览").disabled(true));
        let open = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("打开")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.open_convert_output(cx))
                            .ok();
                    })
            })
        };
        let pick = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("选择文件")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.pick_convert_files(cx)).ok();
                    })
            })
        };
        let start = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .primary()
                    .label("开始")
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| this.start_convert(window, cx))
                            .ok();
                    })
            })
        };
        let start_disabled =
            cx.new(|_| GradientButton::new().primary().label("开始").disabled(true));
        let pause = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("暂停")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.pause_convert(cx)).ok();
                    })
            })
        };
        let pause_disabled = cx.new(|_| GradientButton::new().label("暂停").disabled(true));
        let abort = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("中止")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.abort_convert(cx)).ok();
                    })
            })
        };
        let abort_disabled = cx.new(|_| GradientButton::new().label("中止").disabled(true));
        let column_widths = Rc::new(RefCell::new(Vec::new()));
        let table = cx.new(|cx| {
            TableState::new(ConvertTable::new(view, column_widths.clone()), window, cx)
                .row_selectable(true)
                .col_selectable(false)
                .col_resizable(true)
                .col_movable(false)
        });
        track_column_widths(cx, &table, column_widths);
        Self {
            preset_select,
            speed_select,
            pix_fmt_select,
            audio_select,
            preset: 0,
            crf,
            audio_bitrate,
            output,
            output_kept: String::new(),
            source_mode: false,
            to_source,
            to_source_disabled,
            browse,
            browse_disabled,
            open,
            pick,
            start,
            start_disabled,
            pause,
            pause_disabled,
            abort,
            abort_disabled,
            table,
            sections: SectionScroll::default(),
            echo: SharedString::default(),
            echo_revision: 0,
            row_revision: 0,
            pending: 0,
            session: ConvertSession::default(),
            cancel: None,
            pause_signal: None,
        }
    }
}

pub(crate) fn convert_page(
    state: &mut ConvertPageState,
    palette: Palette,
    mode: ThemeMode,
    collapsed: bool,
    cx: &mut Context<AppView>,
) -> AnyElement {
    let mut page = h_flex().size_full();
    if !collapsed {
        page = page.child(page_nav(
            &NAV,
            state.sections.selected,
            palette,
            mode.is_dark(),
            cx,
            |this, index, cx| this.convert.sections.select(index, cx),
        ));
    }
    page.child(page_body(
        "convert-page",
        &state.sections,
        [
            convert_input_section(state, palette, cx),
            convert_preset_section(state, palette),
            convert_output_section(state, palette),
            convert_echo_section(state, palette, cx),
        ],
    ))
    .into_any_element()
}

fn convert_input_section(
    state: &ConvertPageState,
    palette: Palette,
    cx: &mut Context<AppView>,
) -> AnyElement {
    let desc = if state.session.running() {
        "正在转换，暂时无法添加新视频，右击仍可执行一些操作"
    } else if state.pending > 0 {
        "正在分析视频，全部完成后才能开始转换，右击仍可执行一些操作"
    } else {
        "请将视频拖到下方，或点「选择文件」等待转换，右击执行更多操作"
    };
    section("输入视频", desc, palette)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .mt(px(BLOCK_GAP_FIRST))
                .child(state.pick.clone()),
        )
        .child(
            div()
                .id("convert-table-drop")
                .w_full()
                .h(px(TABLE_HEIGHT))
                .mt(px(BLOCK_GAP))
                // 转换期间干脆不接 drop，让系统的「不可放置」光标也体现出来；
                // handle_convert_drop 里还有一道运行状态兜底。
                .when(!state.session.running(), |this| {
                    this.on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                        this.handle_convert_drop(paths, window, cx);
                    }))
                })
                .child(DataTable::new(&state.table).stripe(true).bordered(true)),
        )
        .into_any_element()
}

/// 第二节：预设与具体参数；宽度三等分，与设置页同一套算法。
fn convert_preset_section(state: &ConvertPageState, palette: Palette) -> AnyElement {
    let preset = state.preset_select.clone();
    let speed = state.speed_select.clone();
    let pix_fmt = state.pix_fmt_select.clone();
    let audio = state.audio_select.clone();

    section(
        "转换预设",
        "选择预设后，会重置具体参数选项为预设值",
        palette,
    )
    .child(
        h_flex()
            .w_full()
            .items_end()
            .gap(px(12.))
            .mt(px(BLOCK_GAP_FIRST))
            .child(field_column("预设", palette, preset))
            .child(field_column("编码速度", palette, speed))
            .child(field_column("像素格式", palette, pix_fmt)),
    )
    .child(
        h_flex()
            .w_full()
            .items_end()
            .gap(px(12.))
            .mt(px(BLOCK_GAP))
            .child(field_column("CRF 画质", palette, state.crf.clone()))
            .child(field_column("音频处理", palette, audio))
            .child(field_column(
                "音频码率",
                palette,
                state.audio_bitrate.clone(),
            )),
    )
    .into_any_element()
}

/// 第三节：输出目录、开始 / 暂停 / 中止。
fn convert_output_section(state: &ConvertPageState, palette: Palette) -> AnyElement {
    let running = state.session.running();
    let browse = if state.source_mode || running {
        state.browse_disabled.clone()
    } else {
        state.browse.clone()
    };
    // 探测没跑完就开跑，晚到的行会以「等待中」留在表里却不参与本批转换；
    // 干脆让「开始」等到 pending 归零。
    let start = if batch_blocked(running, state.pending) {
        state.start_disabled.clone()
    } else {
        state.start.clone()
    };
    // 点过「暂停」后按钮立即禁用，不等当前文件跑完。
    let pause = if running && !state.session.pausing() {
        state.pause.clone()
    } else {
        state.pause_disabled.clone()
    };
    let abort = if running {
        state.abort.clone()
    } else {
        state.abort_disabled.clone()
    };
    let to_source = if running {
        state.to_source_disabled.clone()
    } else {
        state.to_source.clone()
    };
    section("输出选项", "仅支持输出到文件夹", palette)
        .child(
            div().mt(px(BLOCK_GAP_FIRST)).child(field_column(
                "输出目录",
                palette,
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(8.))
                    .child(div().text_sm().child(to_source))
                    .child(div().flex_1().min_w(px(0.)).child(state.output.clone()))
                    .child(browse)
                    .child(state.open.clone()),
            )),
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
                        .child(pause),
                )
                .child(abort),
        )
        .into_any_element()
}

/// 第四节：命令回显。圆角框与总结预览同一套外壳，但内容是纯文本的等宽字体。
///
/// 高度不固定：有多少回显就长多高，整页由右栏滚动容器负责滚动。
fn convert_echo_section(
    state: &ConvertPageState,
    palette: Palette,
    cx: &mut Context<AppView>,
) -> AnyElement {
    let mono = cx.theme().mono_font_family.clone();
    let empty = state.echo.is_empty();
    let running = state.session.running();
    let weak = cx.entity().downgrade();
    section("命令回显", "实时显示外部程序运行情况", palette)
        .child(
            div()
                .id("convert-echo")
                .w_full()
                .mt(px(BLOCK_GAP_FIRST))
                .rounded(palette.radius)
                .border_1()
                .border_color(palette.border)
                .overflow_hidden()
                .context_menu(move |menu, _, _| {
                    let scroll_view = weak.clone();
                    let reset_view = weak.clone();
                    let menu =
                        menu.item(PopupMenuItem::new("滚动到底").on_click(move |_, _, cx| {
                            scroll_view
                                .update(cx, |this, cx| this.scroll_convert_to_bottom(cx))
                                .ok();
                        }));
                    if running {
                        menu
                    } else {
                        menu.item(PopupMenuItem::new("重置回显").on_click(move |_, _, cx| {
                            reset_view
                                .update(cx, |this, cx| this.reset_convert_echo(cx))
                                .ok();
                        }))
                    }
                })
                .child(
                    div()
                        .w_full()
                        .p(px(12.))
                        .font_family(mono)
                        .text_xs()
                        .text_color(if empty { palette.muted } else { palette.text })
                        .child(if empty {
                            SharedString::from("等待开始转换…")
                        } else {
                            state.echo.clone()
                        }),
                ),
        )
        .into_any_element()
}

/// 「输出目录」的读写都留在转换页：设置页只问「要不要跟随默认值」，不直接改控件。
impl ConvertPageState {
    /// 输出框是否还跟着「默认转换目录」：空着或停在旧默认值，且没有任务占用。
    pub(crate) fn output_follows_default(&self, previous_default: &str, cx: &App) -> bool {
        if self.session.running() || self.source_mode {
            return false;
        }
        let current = field_text(&self.output, cx).trim().to_string();
        current.is_empty() || current == previous_default
    }

    /// 把输出框的文本换成新的默认目录。
    pub(crate) fn set_output_dir_text(&self, text: &str, window: &mut Window, cx: &mut App) {
        let input = field_input(&self.output, cx);
        input.update(cx, |state, cx| {
            state.set_value(text.to_string(), window, cx)
        });
    }
}

/// 「滚动到底」：把整个右栏滚动容器的位置移到最底部。
impl AppView {
    pub(crate) fn scroll_convert_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.convert.sections.handle.scroll_to_bottom();
        cx.notify();
    }

    /// 「重置回显」：把回显内容恢复成初始的空态；转换进行中不允许。
    pub(crate) fn reset_convert_echo(&mut self, cx: &mut Context<Self>) {
        if self.convert.session.running() {
            return;
        }
        self.convert.echo = SharedString::default();
        self.convert.echo_revision = 0;
        self.set_status("已重置命令回显", cx);
    }

    /// 「选择文件」：文件对话框与拖放走同一条探测链路。
    pub(crate) fn pick_convert_files(&mut self, cx: &mut Context<Self>) {
        if self.convert.session.running() {
            self.set_status("正在转换，暂时无法添加新视频", cx);
            return;
        }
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
                    this.convert_paths(paths, window, cx);
                })
                .ok();
            }
        })
        .detach();
    }

    /// 拖入视频：每个文件一个后台探测任务，回到前台再建表格行。
    pub(crate) fn handle_convert_drop(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.convert_paths(paths.paths().to_vec(), window, cx);
    }

    /// 拖放与文件对话框的共同入口。
    pub(crate) fn convert_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.convert.session.running() {
            self.set_status("正在转换，暂时无法添加新视频", cx);
            return;
        }
        let Some(ffprobe) = self.settings.ffprobe.resolved.clone() else {
            self.set_status("未找到 FFprobe，请先在「设置 → 外部工具」里指定路径", cx);
            return;
        };

        let mut videos = Vec::new();
        let mut rejected = 0usize;
        for path in paths {
            if path.is_dir() || !crate::tools::is_video_path(&path) {
                rejected += 1;
            } else {
                videos.push(path);
            }
        }
        if videos.is_empty() {
            self.set_status("仅支持视频文件，已忽略拖入的内容", cx);
            return;
        }

        self.convert.pending += videos.len();
        let total = self.convert.pending;
        self.set_status(format!("正在分析 {total} 个文件…"), cx);

        for path in videos {
            let ffprobe = ffprobe.clone();
            let probe_path = path.clone();
            cx.spawn_in(window, async move |this, cx| {
                let result = cx
                    .background_spawn(async move { convert::probe_source(&ffprobe, &probe_path) })
                    .await;
                this.update_in(cx, |this, window, cx| {
                    this.finish_convert_probe(path, result, window, cx);
                })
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

    /// 探测结束：建一行，字幕下拉菜单的选项就是这条视频的内封字幕。
    pub(crate) fn finish_convert_probe(
        &mut self,
        path: PathBuf,
        result: Result<convert::SourceInfo, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.convert.pending = self.convert.pending.saturating_sub(1);
        let name = display_name(&path);
        let (duration, subtitles, error) = match result {
            Ok(info) => (info.duration, info.subtitles, None),
            Err(message) => (None, Vec::new(), Some(message)),
        };

        let mut state = RowState::default();
        if let Some(message) = &error {
            state.status = ConvertStatus::Failed;
            state.error = message.clone();
        }
        let state = Arc::new(Mutex::new(state));

        // 正常路径下开始按钮会在 pending 归零前保持禁用；这里再兜一道：
        // 万一探测结果还是在批次运行中回来，行照常加入，但字幕下拉菜单先禁用，
        // 等下一批开始前统一下发启用态。
        let select = new_subtitle_select(cx, &subtitles, Some(0), self.convert.session.running());
        let progress = cx.new(|_| ThemeProgress::new());

        self.convert.table.update(cx, |table, cx| {
            table.delegate_mut().push(ConvertRow {
                path,
                file_name: name.clone(),
                duration,
                subtitles,
                subtitle_select: select,
                progress,
                state,
            });
            table.refresh(cx);
            cx.notify();
        });

        let count = self.convert.table.read(cx).delegate().len();
        match error {
            Some(message) => self.set_status(format!("分析 {name} 失败：{message}"), cx),
            None => {
                if self.convert.pending > 0 {
                    self.set_status(
                        format!(
                            "已添加 {name}，仍在分析剩余 {} 个文件…",
                            self.convert.pending
                        ),
                        cx,
                    );
                } else {
                    self.set_status(format!("已添加 {name}，共 {count} 个文件"), cx);
                }
            }
        }

        // 勾着「输出到源目录」时，输入框要跟着第一条视频的目录走；转换期间不动它。
        if self.convert.source_mode && !self.convert.session.running() {
            self.sync_convert_source_path(window, cx);
            cx.notify();
        }
    }

    /// 移除一行；转换进行中不允许移除，避免后台任务写一个已经消失的行。
    pub(crate) fn remove_convert_row(&mut self, row_ix: usize, cx: &mut Context<Self>) {
        if self.convert.session.running() {
            self.set_status("转换进行中，暂不能移除文件", cx);
            return;
        }
        let removed = self.convert.table.update(cx, |table, cx| {
            let removed = table.delegate_mut().remove(row_ix);
            table.refresh(cx);
            cx.notify();
            removed
        });
        if let Some(row) = removed {
            self.set_status(format!("已移除 {}", row.file_name), cx);
            // 源目录模式下的显示路径跟着第一行走：删掉第一行后要立刻刷新。
            if self.convert.source_mode {
                cx.spawn(async move |this, cx| {
                    this.update_in(cx, |this, window, cx| {
                        this.sync_convert_source_path(window, cx);
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    /// 预设变化：把速度、像素格式与 CRF 重置成该预设的默认值。
    ///
    /// 下拉菜单已经是逐实例组件，回调直接带新下标；CRF 输入框的写入仍放到
    /// 一次 `update_in` 里 (回调没有可用的 `Window` 引用)。
    pub(crate) fn set_convert_preset(&mut self, index: usize, cx: &mut Context<Self>) {
        // 转换期间预设控件是禁用的，状态不应再被改动；这里兜底防一次意外重置。
        if self.convert.session.running() || index == self.convert.preset {
            return;
        }
        let Some(spec) = convert::PRESETS.get(index) else {
            return;
        };
        self.convert.preset = index;

        self.convert.speed_select.update(cx, |select, cx| {
            select.set_options(spec.speeds.iter().copied(), cx);
            select.set_selected(spec.speed_default, cx);
        });
        self.convert.pix_fmt_select.update(cx, |select, cx| {
            select.set_options(spec.pix_fmt_labels.iter().copied(), cx);
            select.set_selected(spec.pix_fmt_default, cx);
        });

        let crf = spec.crf_default.to_string();
        cx.spawn(async move |this, cx| {
            this.update_in(cx, |this, window, cx| {
                let input = field_input(&this.convert.crf, cx);
                input.update(cx, |state, cx| {
                    state.set_value(crf.clone(), window, cx);
                });
            })
            .ok();
        })
        .detach();

        self.set_status(
            format!("已切换到「{}」，具体参数已重置为预设值", spec.label),
            cx,
        );
    }

    /// 勾选 / 取消「输出到源目录」：切输入框的禁用态、内容与「浏览」按钮的可用性。
    pub(crate) fn toggle_convert_source(
        &mut self,
        checked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if checked == self.convert.source_mode {
            return;
        }
        self.convert.source_mode = checked;
        // 勾选状态与输入框、按钮同源：即使以后有代码路径直接改这个字段，两个勾选框也跟着。
        self.convert
            .to_source
            .update(cx, |checkbox, cx| checkbox.set_checked(checked, cx));
        self.convert
            .to_source_disabled
            .update(cx, |checkbox, cx| checkbox.set_checked(checked, cx));
        if checked {
            // 先记住勾选前的路径，取消勾选时原样恢复。
            self.convert.output_kept = field_text(&self.convert.output, cx);
            self.convert
                .output
                .update(cx, |field, cx| field.set_disabled(true, cx));
            self.sync_convert_source_path(window, cx);
            self.set_status("输出目录已固定为源文件所在目录", cx);
        } else {
            let kept = std::mem::take(&mut self.convert.output_kept);
            self.convert
                .output
                .update(cx, |field, cx| field.set_disabled(false, cx));
            let input = field_input(&self.convert.output, cx);
            input.update(cx, |state, cx| state.set_value(kept.clone(), window, cx));
            self.set_status("已恢复自定义输出目录", cx);
        }
        cx.notify();
    }

    /// 把输入框的内容改成第一条视频的源目录 (勾选「输出到源目录」期间)。
    fn sync_convert_source_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self
            .convert
            .table
            .read(cx)
            .delegate()
            .source_dir()
            .map(|dir| dir.display().to_string())
            .unwrap_or_default();
        let input = field_input(&self.convert.output, cx);
        input.update(cx, |state, cx| state.set_value(text, window, cx));
    }

    /// 选择输出目录。
    pub(crate) fn browse_convert_output(&mut self, cx: &mut Context<Self>) {
        if self.convert.source_mode {
            self.set_status("已勾选「输出到源目录」，请先取消勾选再浏览", cx);
            return;
        }
        let options = PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(SharedString::from("选择转换输出目录")),
        };
        let receiver = cx.prompt_for_paths(options);
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(path) = paths.into_iter().next()
            {
                let text = path.display().to_string();
                this.update_in(cx, |this, window, cx| {
                    let input = field_input(&this.convert.output, cx);
                    input.update(cx, |state, cx| state.set_value(text.clone(), window, cx));
                    this.set_status(format!("转换输出目录已设为 {text}"), cx);
                })
                .ok();
            }
        })
        .detach();
    }

    /// 打开当前输出目录 (源目录模式打开第一条视频所在的目录)。
    pub(crate) fn open_convert_output(&mut self, cx: &mut Context<Self>) {
        let text = if self.convert.source_mode {
            self.convert
                .table
                .read(cx)
                .delegate()
                .source_dir()
                .map(|dir| dir.display().to_string())
                .unwrap_or_default()
        } else {
            field_text(&self.convert.output, cx).trim().to_string()
        };
        if text.is_empty() {
            self.set_status("请先选择输出目录", cx);
            return;
        }
        let dir = PathBuf::from(&text);
        if std::fs::create_dir_all(&dir).is_err() || !dir.is_dir() {
            self.set_status(format!("无法打开输出目录 {text}"), cx);
            return;
        }
        cx.open_with_system(&dir);
        self.set_status(format!("已打开输出目录 {text}"), cx);
    }

    /// 按界面参数启动一批转换。
    pub(crate) fn start_convert(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.convert.session.running() {
            self.set_status("已有转换任务在进行中，请等待完成或点「中止」", cx);
            return;
        }
        // 与按钮的禁用条件同源：探测还没回来时不能开跑，否则这批会漏掉晚到的行。
        if self.convert.pending > 0 {
            self.set_status(
                format!(
                    "仍有 {} 个视频在分析，请等分析完成后开始",
                    self.convert.pending
                ),
                cx,
            );
            return;
        }
        let Some(ffmpeg) = self.settings.ffmpeg.resolved.clone() else {
            self.set_status("未找到 FFmpeg，请先在「设置 → 外部工具」里指定路径", cx);
            return;
        };

        let preset_index = self
            .convert
            .preset_select
            .read(cx)
            .selected_index()
            .unwrap_or(0);
        let spec = convert::preset(preset_index);
        let speed_index = self
            .convert
            .speed_select
            .read(cx)
            .selected_index()
            .unwrap_or(spec.speed_default);
        let speed = spec
            .speeds
            .get(speed_index)
            .copied()
            .unwrap_or("medium")
            .to_string();
        let pix_index = self
            .convert
            .pix_fmt_select
            .read(cx)
            .selected_index()
            .unwrap_or(spec.pix_fmt_default);
        let pix_fmt = spec
            .pix_fmt_values
            .get(pix_index)
            .copied()
            .unwrap_or("yuv420p")
            .to_string();
        let audio = convert::AudioMode::from_index(
            self.convert
                .audio_select
                .read(cx)
                .selected_index()
                .unwrap_or(0),
        );

        let crf_text = field_text(&self.convert.crf, cx).trim().to_string();
        let Ok(crf) = crf_text.parse::<u32>() else {
            self.set_status("CRF 需要是整数，请检查「转换预设」里的输入", cx);
            return;
        };
        if crf < spec.crf_min || crf > spec.crf_max {
            self.set_status(
                format!(
                    "CRF 需要落在 {} ~ {} 之间 (当前 {})",
                    spec.crf_min, spec.crf_max, crf
                ),
                cx,
            );
            return;
        }

        let output_dir = if self.convert.source_mode {
            None
        } else {
            let text = field_text(&self.convert.output, cx).trim().to_string();
            if text.is_empty() {
                self.set_status("请先选择输出目录，或勾选「输出到源目录」", cx);
                return;
            }
            let dir = PathBuf::from(&text);
            if std::fs::create_dir_all(&dir).is_err() {
                self.set_status(format!("无法创建输出目录 {text}"), cx);
                return;
            }
            Some(dir)
        };

        let params = ConvertParams {
            preset: preset_index,
            crf,
            speed,
            pix_fmt,
            audio,
            audio_bitrate: field_text(&self.convert.audio_bitrate, cx)
                .trim()
                .to_string(),
            faststart: true,
        };

        let rows = self.convert.table.read(cx).delegate().rows().to_vec();
        if rows.is_empty() {
            self.set_status("请先拖入要转换的视频", cx);
            return;
        }

        let mut jobs = Vec::new();
        // 同一批里同名源文件的输出要去重：`A/01.mkv` 与 `B/01.mp4` 不能都落到
        // `01_结果.mp4`，否则后一个会被「已存在，跳过」静默吃掉。
        let mut used_outputs = HashSet::new();
        for row in rows {
            let output =
                convert::unique_output_path(&row.path, output_dir.as_deref(), &mut used_outputs);
            let output_ready = output_ready(&output);
            let status = row.state.lock_recovered().status;
            // 暂停后再次点「开始」：已经完成的文件不要退回等待，也不要重跑。
            if status == ConvertStatus::Done && output_ready {
                continue;
            }
            row.progress.update(cx, |bar, cx| bar.set_value(0., cx));
            // 选项最后一项「关闭」的下标等于字幕数量，`get` 取不到即表示不烧字幕。
            let subtitle = row
                .subtitle_select
                .read(cx)
                .selected_index()
                .and_then(|index| row.subtitles.get(index).cloned());

            if row.duration.is_none() {
                set_convert_row(&row.state, |state| {
                    state.status = ConvertStatus::Failed;
                    state.error = "缺少视频时长，无法计算进度".to_string();
                    state.revision += 1;
                });
                continue;
            }
            if output_ready {
                set_convert_row(&row.state, |state| {
                    state.status = ConvertStatus::Skipped;
                    state.error.clear();
                    state.revision += 1;
                });
                continue;
            }
            if let Some(track) = &subtitle
                && !track.text
            {
                set_convert_row(&row.state, |state| {
                    state.status = ConvertStatus::Failed;
                    state.error = format!("「{}」是图形字幕，无法烧录", track.label);
                    state.revision += 1;
                });
                continue;
            }

            set_convert_row(&row.state, |state| state.reset());
            jobs.push(ConvertJob {
                row: row.state.clone(),
                source: row.path.clone(),
                output,
                duration: row.duration,
                subtitle,
            });
        }

        self.convert.table.update(cx, |table, cx| {
            table.refresh(cx);
            cx.notify();
        });

        if jobs.is_empty() {
            self.set_status("没有可转换的文件 (已存在或缺少必要信息)", cx);
            return;
        }

        let state = Arc::new(Mutex::new(BatchState::default()));
        let mut events = {
            let Ok(guard) = state.lock() else {
                self.set_status("无法初始化转换状态", cx);
                return;
            };
            guard.signal.subscribe()
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let pause = Arc::new(AtomicBool::new(false));
        let job_id = self.convert.session.start();
        self.convert.cancel = Some(cancel.clone());
        self.convert.pause_signal = Some(pause.clone());
        self.set_convert_preset_enabled(false, cx);
        self.convert
            .output
            .update(cx, |field, cx| field.set_disabled(true, cx));
        let checked = self.convert.source_mode;
        self.convert
            .to_source_disabled
            .update(cx, |checkbox, cx| checkbox.set_checked(checked, cx));
        self.set_subtitle_selects_disabled(true, cx);
        self.convert.echo = SharedString::default();
        self.convert.echo_revision = 0;
        self.convert.row_revision = 0;
        let total = jobs.len();
        self.set_status(format!("开始转换 {total} 个文件…"), cx);

        convert::spawn_batch(ffmpeg, params, jobs, state.clone(), cancel, pause);

        cx.spawn(async move |this, cx| {
            loop {
                // 先读当前快照，再等下一次信号；启动与结束都不会漏。
                let keep_going = this
                    .update(cx, |this, cx| {
                        let snapshot = {
                            let guard = state.lock_recovered();
                            // 回显可能几百 KB：只有版本号变了才克隆，别逐 tick 复制。
                            let echo = (guard.echo_revision != this.convert.echo_revision)
                                .then(|| guard.echo.clone());
                            (guard.finished, guard.paused, echo, guard.echo_revision)
                        };
                        this.apply_convert_snapshot(
                            job_id, snapshot.0, snapshot.1, snapshot.2, snapshot.3, cx,
                        )
                    })
                    .unwrap_or(false);
                if !keep_going {
                    break;
                }
                if !events.changed().await {
                    break;
                }
            }
            // 兜底：不管是哪个出口退出的轮询 (锁中毒、信号通道关闭、界面被丢弃)，
            // 都要把会话从「转换中」放出来，否则「开始」永远禁用、中止也按不动。
            this.update(cx, |this, cx| this.release_convert_session(job_id, cx))
                .ok();
        })
        .detach();
    }

    /// 轮询循环的兜底收尾：只有当前批次还占着会话时才动手。
    ///
    /// 后台线程可能还在跑，所以在放行的同时把取消置位，让它在下个检查点收尾；
    /// 状态栏说清「已释放界面」而不是假装转换成功。
    fn release_convert_session(&mut self, job_id: u64, cx: &mut Context<Self>) {
        if self.convert.session.active() != Some(job_id) {
            return;
        }
        if let Some(cancel) = &self.convert.cancel {
            cancel.store(true, Ordering::SeqCst);
        }
        self.convert.session.finish();
        self.convert.cancel = None;
        self.convert.pause_signal = None;
        self.set_convert_preset_enabled(true, cx);
        let output_disabled = self.convert.source_mode;
        self.convert
            .output
            .update(cx, |field, cx| field.set_disabled(output_disabled, cx));
        self.set_subtitle_selects_disabled(false, cx);
        self.set_status("转换轮询中断，已释放界面；后台会在下一个检查点收尾", cx);
        cx.notify();
    }

    /// 把一次轮询快照写进界面；返回是否继续轮询。
    fn apply_convert_snapshot(
        &mut self,
        job_id: u64,
        finished: bool,
        paused: bool,
        echo: Option<String>,
        echo_revision: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let action = self.convert.session.poll(job_id, finished);
        if matches!(&action, BatchPoll::Ignore) {
            return false;
        }

        if let Some(echo) = echo {
            self.convert.echo_revision = echo_revision;
            self.convert.echo = echo.into();
            // 回显区不在表格里，必须让外壳自己重绘，否则要等到任务结束才看得到新内容。
            cx.notify();
        }

        // 行状态在共享结构里：进度写进每行的 ThemeProgress，其余文字走表格重绘。
        let rows = self.convert.table.read(cx).delegate().rows().to_vec();
        let mut revision = 0u64;
        for row in &rows {
            let (row_revision, progress) = {
                let state = row.state.lock_recovered();
                (state.revision, state.progress)
            };
            revision = revision.wrapping_add(row_revision);
            row.progress
                .update(cx, |bar, cx| bar.set_value(progress, cx));
        }
        if revision != self.convert.row_revision {
            self.convert.row_revision = revision;
            self.convert.table.update(cx, |_, cx| cx.notify());
        }

        if let BatchPoll::Finish { cancelled: aborted } = &action {
            let aborted = *aborted;
            self.convert.session.finish();
            self.convert.cancel = None;
            self.convert.pause_signal = None;
            self.set_convert_preset_enabled(true, cx);
            let output_disabled = self.convert.source_mode;
            self.convert
                .output
                .update(cx, |field, cx| field.set_disabled(output_disabled, cx));
            self.set_subtitle_selects_disabled(false, cx);
            let (done, failed, cancelled, skipped, pending) = self.convert_counts(cx);
            let message = if paused {
                format!(
                    "转换已暂停：完成 {done} 个，失败 {failed} 个，跳过 {skipped} 个，剩余 {pending} 个等待继续"
                )
            } else if aborted || cancelled > 0 {
                format!(
                    "转换已中止：完成 {done} 个，失败 {failed} 个，跳过 {skipped} 个，中止 {cancelled} 个"
                )
            } else {
                format!("转换完成：成功 {done} 个，失败 {failed} 个，跳过 {skipped} 个")
            };
            self.set_status(message, cx);
            return false;
        }
        true
    }

    /// 统计表格里各种状态的数量：(完成, 失败, 中止, 跳过, 等待)。
    ///
    /// 「跳过」也要进文案：一批 10 个文件里 3 个已存在时，只报完成 / 失败会让总数
    /// 对不上，用户以为有文件没处理。
    fn convert_counts(&self, cx: &App) -> (usize, usize, usize, usize, usize) {
        let mut done = 0;
        let mut failed = 0;
        let mut cancelled = 0;
        let mut skipped = 0;
        let mut pending = 0;
        for row in self.convert.table.read(cx).delegate().rows() {
            let state = row.state.lock_recovered();
            match state.status {
                ConvertStatus::Done => done += 1,
                ConvertStatus::Failed => failed += 1,
                ConvertStatus::Cancelled => cancelled += 1,
                ConvertStatus::Skipped => skipped += 1,
                ConvertStatus::Pending => pending += 1,
                ConvertStatus::Running => {}
            }
        }
        (done, failed, cancelled, skipped, pending)
    }

    /// 暂停：当前文件继续跑完，后台线程在下一个文件边界处停下。
    pub(crate) fn pause_convert(&mut self, cx: &mut Context<Self>) {
        if !self.convert.session.running() {
            self.set_status("当前没有正在进行的转换", cx);
            return;
        }
        if !self.convert.session.request_pause() {
            let message = if self.convert.session.cancelled() {
                "正在中止转换，无法暂停"
            } else {
                "已经在暂停中，当前文件跑完就会停下"
            };
            self.set_status(message, cx);
            return;
        }
        if let Some(pause) = &self.convert.pause_signal {
            pause.store(true, Ordering::SeqCst);
        }
        self.set_status("正在完成当前文件，之后暂停…", cx);
    }

    /// 转换期间禁用预设区，结束后恢复；下拉菜单在渲染时按状态禁用，
    /// 两个输入框由这里切换禁用态。
    fn set_convert_preset_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.convert
            .crf
            .update(cx, |field, cx| field.set_disabled(!enabled, cx));
        self.convert
            .audio_bitrate
            .update(cx, |field, cx| field.set_disabled(!enabled, cx));
    }

    /// 转换期间禁用每行的字幕下拉菜单；重建控件时保留原来的选中项。
    fn set_subtitle_selects_disabled(&mut self, disabled: bool, cx: &mut Context<Self>) {
        let rows = self.convert.table.read(cx).delegate().rows().to_vec();
        let selects: Vec<Entity<GradientSelect>> = rows
            .iter()
            .map(|row| {
                let selected = row.subtitle_select.read(cx).selected_index();
                new_subtitle_select(cx, &row.subtitles, selected, disabled)
            })
            .collect();
        self.convert.table.update(cx, |table, cx| {
            for (row, select) in table.delegate_mut().rows.iter_mut().zip(selects) {
                row.subtitle_select = select;
            }
            cx.notify();
        });
    }

    /// 中止当前批次：后台线程在下一次检查点杀掉子进程。
    pub(crate) fn abort_convert(&mut self, cx: &mut Context<Self>) {
        if !self.convert.session.running() {
            self.set_status("当前没有正在进行的转换", cx);
            return;
        }
        if !self.convert.session.request_abort() {
            self.set_status("正在中止转换，请稍候", cx);
            return;
        }
        if let Some(cancel) = &self.convert.cancel {
            cancel.store(true, Ordering::SeqCst);
        }
        self.set_status("正在中止转换…", cx);
    }
}

/// 目标文件已存在且非空：按「已存在，跳过」处理，避免覆盖用户的结果。
fn output_ready(path: &Path) -> bool {
    path.metadata()
        .map(|metadata| metadata.len() > 0)
        .unwrap_or(false)
}

fn set_convert_row(state: &Arc<Mutex<RowState>>, update: impl FnOnce(&mut RowState)) {
    update(&mut state.lock_recovered());
}

/// 「开始」是否应该被禁用：批次在跑，或还有探测没回来。
fn batch_blocked(running: bool, pending: usize) -> bool {
    running || pending > 0
}

#[cfg(test)]
mod tests {
    use super::{batch_blocked, subtitle_options};
    use crate::convert::SubtitleTrack;

    #[test]
    fn existing_non_empty_outputs_are_skipped() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-output-ready-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("output.mp4");
        assert!(!super::output_ready(&path), "不存在的输出不能算就绪");
        std::fs::write(&path, b"").unwrap();
        assert!(!super::output_ready(&path), "空文件不能算就绪");
        std::fs::write(&path, b"x").unwrap();
        assert!(super::output_ready(&path), "非空输出应当跳过");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_probes_block_starting_a_batch() {
        assert!(batch_blocked(false, 1), "还有探测没回来时不能开始");
        assert!(batch_blocked(true, 0), "批次运行中不能重复开始");
        assert!(!batch_blocked(false, 0), "空闲且探测完成时应当可以开始");
    }

    #[test]
    fn subtitle_options_end_with_close_only_when_there_are_subtitles() {
        assert!(subtitle_options(&[]).is_empty());

        let tracks = vec![SubtitleTrack {
            ordinal: 0,
            label: "中文 (SRT)".to_string(),
            codec: "subrip".to_string(),
            text: true,
        }];
        let options = subtitle_options(&tracks);
        assert_eq!(options.len(), 2);
        assert_eq!(options[0], "中文 (SRT)");
        assert_eq!(options[1], "关闭");
    }
}
