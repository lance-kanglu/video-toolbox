//! 应用外壳：顶栏、状态栏、页面切换与跨页面状态。
//!
//! 只有一根视图实体：页面都是它的渲染分支，输入框、分段控件与表格各是独立实体。
//! 表格的右键菜单拿不到外壳，所以委托里存一份 `WeakEntity<AppView>` 把动作送回来。

use crate::config::Config;
use crate::platform::TitlebarAppearance;
use crate::probe::{MediaEntry, Tools as AnalyzeTools};
use crate::theme::{self, Palette};
use crate::tools::{self, Tool};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, TableDelegate, TableState};
use gpui_kit::component::{ActiveTheme as _, IconName as ComponentIconName, ThemeMode, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use gpui_kit_skeuomorph::{DoubleBorderInput, GradientButton, GradientSegmented};
use std::path::{Path, PathBuf};

/// 启动时切到某一页，供截图核对构造确定的画面。
pub const PAGE_ENV: &str = "VIDEO_TOOLBOX_PAGE";
const TOP_BAR_HEIGHT: f32 = 48.;
const STATUS_BAR_HEIGHT: f32 = 26.;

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

/// 外部工具的一整套控件：输入框、两个按钮与当前生效路径。
pub(crate) struct ToolField {
    pub(crate) tool: Tool,
    pub(crate) input: Entity<InputState>,
    /// 双层边框输入框的外观与聚焦环由样式库组件负责。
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
        window: &mut Window,
        cx: &mut Context<AppView>,
    ) -> Self {
        let detected = tools::detect(tool);
        let manual = stored
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        // 有手动指定就用手动路径，否则跟随自动检测结果。
        let resolved = match &manual {
            Some(text) => tools::resolve_user_path(text),
            None => detected.clone(),
        };
        let initial = manual.or_else(|| detected.as_ref().map(display_path));

        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tool.placeholder())
                .clean_on_escape()
        });
        if let Some(text) = &initial {
            input.update(cx, |state, cx| state.set_value(text.clone(), window, cx));
        }

        let field = cx.new(|cx| DoubleBorderInput::new(input.clone(), window, cx));

        let browse = {
            let weak = weak.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("浏览")
                    .icon(ComponentIconName::FolderOpen)
                    .tooltip("选择可执行文件")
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
                    .icon(ComponentIconName::RefreshCw)
                    .tooltip("重新按环境变量 / PATH 检测")
                    .on_click(move |_, window, cx| {
                        weak.update(cx, |this, cx| this.auto_tool(tool, window, cx))
                            .ok();
                    })
            })
        };

        Self {
            tool,
            input,
            field,
            browse,
            auto_button,
            resolved,
        }
    }
}

/// 详情表格的委托：行数据在这里，右键菜单通过弱引用把动作送回外壳。
pub(crate) struct EntriesTable {
    pub(crate) entries: Vec<MediaEntry>,
    view: WeakEntity<AppView>,
}

impl EntriesTable {
    fn new(view: WeakEntity<AppView>) -> Self {
        Self {
            entries: Vec::new(),
            view,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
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
        column.resizable(false).movable(false)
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
        let text = match col_ix {
            0 => entry.file_name.clone(),
            1 => entry.container.clone(),
            2 => entry.video_codec.clone(),
            3 => entry.resolution.clone(),
            4 => entry.audio_codec.clone(),
            _ => entry.audio_meta.clone(),
        };
        div().truncate().child(text).into_any_element()
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        if self.entries.get(row_ix).is_none() {
            return menu;
        }
        let view = self.view.clone();
        let view_for_delete = self.view.clone();
        // 删除是不可逆操作：用主题的语义色 (danger) 标出来，菜单项本身不带图标。
        let danger = cx.theme().danger;

        menu.item(
            PopupMenuItem::new("复制信息标签").on_click(move |_, _, cx| {
                view.update(cx, |this, cx| this.copy_entry(row_ix, cx)).ok();
            }),
        )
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
    pub(crate) table: Entity<TableState<EntriesTable>>,
    pub(crate) pending: usize,
    pub(crate) status: SharedString,
    pub(crate) ffprobe: ToolField,
    pub(crate) mediainfo: ToolField,
    /// 程序写输入框 (自动 / 浏览) 时置位，避免把写入当成用户编辑。
    suppress_tool_change: bool,
    config: Config,
    titlebar: TitlebarAppearance,
    /// 信息页整页滚动位置：最小窗口下固定内容加表格最小高度会超出可视区。
    pub(crate) info_scroll: ScrollHandle,
    /// 设置页右栏的滚动位置：窗口最小 600 × 400 时两套工具行会超出高度。
    pub(crate) settings_scroll: ScrollHandle,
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
        let page = Page::from_env().unwrap_or(Page::Info);

        let ffprobe = ToolField::new(
            Tool::Ffprobe,
            config.ffprobe.as_deref(),
            weak.clone(),
            window,
            cx,
        );
        let mediainfo = ToolField::new(
            Tool::Mediainfo,
            config.mediainfo.as_deref(),
            weak.clone(),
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

        let table = cx.new(|cx| {
            TableState::new(EntriesTable::new(weak.clone()), window, cx)
                .row_selectable(true)
                .col_resizable(false)
                .col_movable(false)
        });

        let mut subscriptions = Vec::new();
        for (tool, input) in [
            (Tool::Ffprobe, ffprobe.input.clone()),
            (Tool::Mediainfo, mediainfo.input.clone()),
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

        // 跟随系统深浅色：手动选过之后不再跟随。
        let weak_for_appearance = weak.clone();
        subscriptions.push(window.observe_window_appearance(move |window, cx| {
            let appearance = window.appearance();
            weak_for_appearance
                .update(cx, |this, cx| this.on_system_appearance(appearance, cx))
                .ok();
        }));

        Self {
            page,
            palette,
            mode,
            primary,
            mode_override: forced,
            nav,
            mode_switch,
            table,
            pending: 0,
            status: SharedString::from("就绪"),
            ffprobe,
            mediainfo,
            suppress_tool_change: false,
            config,
            titlebar: TitlebarAppearance::default(),
            info_scroll: ScrollHandle::new(),
            settings_scroll: ScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn select_page(&mut self, index: usize, cx: &mut Context<Self>) {
        self.page = Page::from_index(index);
        cx.notify();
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
                    table.delegate_mut().entries.push(entry);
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
            if row_ix >= table.delegate().len() {
                return None;
            }
            let entry = table.delegate_mut().entries.remove(row_ix);
            table.refresh(cx);
            cx.notify();
            Some(entry)
        });
        if let Some(entry) = removed {
            self.set_status(format!("已删除 {}", entry.file_name), cx);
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
            Tool::Ffprobe => &self.ffprobe,
            Tool::Mediainfo => &self.mediainfo,
        }
    }

    fn tool_field_mut(&mut self, tool: Tool) -> &mut ToolField {
        match tool {
            Tool::Ffprobe => &mut self.ffprobe,
            Tool::Mediainfo => &mut self.mediainfo,
        }
    }

    /// 程序写输入框：置位抑制标志，避免这次写入被当成用户编辑。
    fn write_tool_text(
        &mut self,
        tool: Tool,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.suppress_tool_change = true;
        let input = self.tool_field(tool).input.clone();
        input.update(cx, |state, cx| state.set_value(text, window, cx));
        self.suppress_tool_change = false;
    }

    fn on_tool_edited(&mut self, tool: Tool, text: String, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        let auto = text.is_empty();
        let resolved = if auto {
            tools::detect(tool)
        } else {
            tools::resolve_user_path(&text)
        };
        {
            let field = self.tool_field_mut(tool);
            field.resolved = resolved;
        }
        let stored = if auto { None } else { Some(text.clone()) };
        match tool {
            Tool::Ffprobe => self.config.ffprobe = stored,
            Tool::Mediainfo => self.config.mediainfo = stored,
        }
        self.config.save();

        let resolved = self.tool_field(tool).resolved.as_ref().map(display_path);
        let message = match resolved {
            Some(path) => format!("{} 路径：{path}", tool.label()),
            None => format!("未找到 {}，请手动指定可执行文件", tool.label()),
        };
        self.set_status(message, cx);
    }

    fn auto_tool(&mut self, tool: Tool, window: &mut Window, cx: &mut Context<Self>) {
        let detected = tools::detect(tool);
        let text = detected.as_ref().map(display_path).unwrap_or_default();
        {
            let field = self.tool_field_mut(tool);
            field.resolved = detected.clone();
        }
        match tool {
            Tool::Ffprobe => self.config.ffprobe = None,
            Tool::Mediainfo => self.config.mediainfo = None,
        }
        self.config.save();
        self.write_tool_text(tool, text, window, cx);

        let message = match &detected {
            Some(path) => format!("已重新检测 {}：{}", tool.label(), display_path(path)),
            None => format!("未找到 {}，请点击「浏览」手动指定", tool.label()),
        };
        self.set_status(message, cx);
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
            if let Ok(Ok(Some(paths))) = receiver.await {
                if let Some(path) = paths.into_iter().next() {
                    this.update_in(cx, |this, window, cx| {
                        this.apply_manual_path(tool, path, window, cx);
                    })
                    .ok();
                }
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
            Tool::Ffprobe => self.config.ffprobe = Some(text.clone()),
            Tool::Mediainfo => self.config.mediainfo = Some(text.clone()),
        }
        self.config.save();
        self.write_tool_text(tool, text.clone(), window, cx);
        self.set_status(format!("{} 已设为 {text}", tool.label()), cx);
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
            .child(self.nav.clone())
            .child(self.mode_switch.clone())
            .into_any_element()
    }

    fn status_bar(&self, cx: &App) -> AnyElement {
        let palette = self.palette;
        let count = self.table.read(cx).delegate().len();
        let tools = format!(
            "FFprobe {} · MediaInfo {}",
            availability(self.ffprobe.resolved.is_some()),
            availability(self.mediainfo.resolved.is_some())
        );
        div()
            .h(px(STATUS_BAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .px(px(16.))
            .text_xs()
            .text_color(palette.muted)
            .border_t_1()
            .border_color(palette.border)
            .child(div().truncate().child(self.status.clone()))
            .child(
                div()
                    .flex_shrink_0()
                    .ml(px(12.))
                    .child(format!("共 {count} 条 · {tools}")),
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
            Page::Download => self.placeholder_page("下载"),
            Page::Convert => self.placeholder_page("转换"),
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
                    .bg(palette.panel)
                    .child(content),
            )
            .child(self.status_bar(cx))
    }
}

fn display_path(path: &PathBuf) -> String {
    path.display().to_string()
}

pub(crate) fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string())
}

fn availability(available: bool) -> &'static str {
    if available { "就绪" } else { "未找到" }
}
