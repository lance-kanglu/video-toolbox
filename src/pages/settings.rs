//! 设置界面：左侧导航 + 右侧主体。
//!
//! 导航条目的标题与主体标题同一套文案：外部工具、Whisper 参数、AI 模型、保存。
//! 四节都是滚动容器的直接子元素，点导航项就按子元素下标滚到对应一节；
//! 导航、右栏滚动容器与每一节的骨架都与下载页共用 `pages` 里的同一套构件。

use crate::app::{AppView, ToolField, field_input, text_area, text_field};
use crate::config::{
    Config, VISUAL_CHECK_LABELS, VisualCheckMode, WHISPER_DEVICES, WHISPER_LANGUAGES,
    WHISPER_MODELS,
};
use crate::pages::{
    BLOCK_GAP, BLOCK_GAP_FIRST, Nav, SectionScroll, equal_column_width, field_column, page_body,
    page_nav, section,
};
use crate::theme::Palette;
use crate::tools::Tool;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::{ThemeMode, h_flex, v_flex};
use gpui_kit::*;
use gpui_kit_skeuomorph::{DoubleBorderField, DoubleBorderInput, GradientButton, GradientSelect};
use std::path::Path;

/// 导航条目与右栏四节一一对应，文案是同一套说法。
const NAV: Nav = Nav::new(
    "settings-nav",
    "设置导航",
    &["外部工具", "Whisper 参数", "AI 模型", "保存"],
);

/// 设置页自己的控件、订阅与滚动位置。
pub(crate) struct SettingsPageState {
    pub(crate) ffmpeg: ToolField,
    pub(crate) ffprobe: ToolField,
    pub(crate) mediainfo: ToolField,
    pub(crate) whisper: ToolField,
    pub(crate) ytdlp: ToolField,
    pub(crate) node: ToolField,
    pub(crate) whisper_model_select: Entity<GradientSelect>,
    pub(crate) whisper_language_select: Entity<GradientSelect>,
    pub(crate) whisper_device_select: Entity<GradientSelect>,
    pub(crate) downloads_dir: Entity<DoubleBorderInput>,
    pub(crate) downloads_dir_browse: Entity<GradientButton>,
    pub(crate) config_dir_field: Entity<DoubleBorderInput>,
    pub(crate) config_dir_open: Entity<GradientButton>,
    pub(crate) ai_base_url: Entity<DoubleBorderInput>,
    pub(crate) ai_key: Entity<DoubleBorderInput>,
    pub(crate) ai_model: Entity<DoubleBorderInput>,
    pub(crate) ai_visual_select: Entity<GradientSelect>,
    pub(crate) ai_prompt: Entity<DoubleBorderInput>,
    pub(crate) convert_dir: Entity<DoubleBorderInput>,
    pub(crate) convert_dir_browse: Entity<GradientButton>,
    pub(crate) sections: SectionScroll,
    /// 程序写输入框 (自动 / 浏览) 时置位，避免把写入当成用户编辑。
    pub(crate) suppress_tool_change: bool,
}

impl SettingsPageState {
    pub(crate) fn new(
        view: WeakEntity<AppView>,
        config: &Config,
        bin_dir: &Path,
        window: &mut Window,
        cx: &mut Context<AppView>,
    ) -> (Self, Vec<Subscription>) {
        let ffmpeg = ToolField::new(
            Tool::Ffmpeg,
            config.ffmpeg.as_deref(),
            view.clone(),
            bin_dir,
            window,
            cx,
        );
        let ffprobe = ToolField::new(
            Tool::Ffprobe,
            config.ffprobe.as_deref(),
            view.clone(),
            bin_dir,
            window,
            cx,
        );
        let mediainfo = ToolField::new(
            Tool::Mediainfo,
            config.mediainfo.as_deref(),
            view.clone(),
            bin_dir,
            window,
            cx,
        );
        let whisper = ToolField::new(
            Tool::Whisper,
            config.whisper_server.as_deref(),
            view.clone(),
            bin_dir,
            window,
            cx,
        );
        let ytdlp = ToolField::new(
            Tool::Ytdlp,
            config.ytdlp.as_deref(),
            view.clone(),
            bin_dir,
            window,
            cx,
        );
        let node = ToolField::new(
            Tool::Node,
            config.node.as_deref(),
            view.clone(),
            bin_dir,
            window,
            cx,
        );

        let select_width = equal_column_width(window, true, 3, 12.);
        let whisper_model_select = {
            let view = view.clone();
            cx.new(|_| {
                GradientSelect::new(select_width, WHISPER_MODELS)
                    .selected(config.whisper.model_index())
                    .on_select(move |index, _, cx| {
                        view.update(cx, |this, cx| {
                            this.set_whisper_index(WhisperChoice::Model, index, cx)
                        })
                        .ok();
                    })
            })
        };
        let whisper_language_select = {
            let view = view.clone();
            cx.new(|_| {
                GradientSelect::new(select_width, WHISPER_LANGUAGES)
                    .selected(config.whisper.language_index())
                    .on_select(move |index, _, cx| {
                        view.update(cx, |this, cx| {
                            this.set_whisper_index(WhisperChoice::Language, index, cx)
                        })
                        .ok();
                    })
            })
        };
        let whisper_device_select = {
            let view = view.clone();
            cx.new(|_| {
                GradientSelect::new(select_width, WHISPER_DEVICES)
                    .selected(config.whisper.device_index())
                    .on_select(move |index, _, cx| {
                        view.update(cx, |this, cx| {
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
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("浏览")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.browse_downloads_dir(cx))
                            .ok();
                    })
            })
        };
        let config_dir_field = text_field(cx, window, &config.dir.display().to_string(), "", false);
        config_dir_field.update(cx, |field, cx| field.set_disabled(true, cx));
        let config_dir_open = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("打开")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.open_config_dir(cx)).ok();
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
        let ai_visual_select = {
            let view = view.clone();
            cx.new(|_| {
                GradientSelect::new(select_width, VISUAL_CHECK_LABELS)
                    .selected(config.ai.visual_check.index())
                    .on_select(move |index, _, cx| {
                        view.update(cx, |this, cx| this.set_visual_check_index(index, cx))
                            .ok();
                    })
            })
        };
        let ai_prompt = text_area(cx, window, &config.ai.prompt, "总结用的系统提示词");
        let convert_dir = text_field(
            cx,
            window,
            &config.convert_dir().display().to_string(),
            "默认与下载保存目录相同",
            false,
        );
        let convert_dir_browse = {
            let view = view.clone();
            cx.new(|_| {
                GradientButton::new()
                    .label("浏览")
                    .on_click(move |_, _, cx| {
                        view.update(cx, |this, cx| this.browse_convert_dir(cx)).ok();
                    })
            })
        };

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
                    if !matches!(event, InputEvent::Change) || this.settings.suppress_tool_change {
                        return;
                    }
                    let text = state.read(cx).value().to_string();
                    this.on_tool_edited(tool, text, cx);
                },
            ));
        }
        let ai_fields: [(&'static str, Entity<DoubleBorderInput>); 3] = [
            ("base_url", ai_base_url.clone()),
            ("api_key", ai_key.clone()),
            ("model", ai_model.clone()),
        ];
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
        let state = Self {
            ffmpeg,
            ffprobe,
            mediainfo,
            whisper,
            ytdlp,
            node,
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
            ai_visual_select,
            ai_prompt,
            convert_dir,
            convert_dir_browse,
            sections: SectionScroll::default(),
            suppress_tool_change: false,
        };
        (state, subscriptions)
    }

    pub(crate) fn tool_field(&self, tool: Tool) -> &ToolField {
        match tool {
            Tool::Ffmpeg => &self.ffmpeg,
            Tool::Ffprobe => &self.ffprobe,
            Tool::Mediainfo => &self.mediainfo,
            Tool::Whisper => &self.whisper,
            Tool::Ytdlp => &self.ytdlp,
            Tool::Node => &self.node,
        }
    }

    pub(crate) fn tool_field_mut(&mut self, tool: Tool) -> &mut ToolField {
        match tool {
            Tool::Ffmpeg => &mut self.ffmpeg,
            Tool::Ffprobe => &mut self.ffprobe,
            Tool::Mediainfo => &mut self.mediainfo,
            Tool::Whisper => &mut self.whisper,
            Tool::Ytdlp => &mut self.ytdlp,
            Tool::Node => &mut self.node,
        }
    }
}

impl SettingsPageState {
    pub(crate) fn render(
        &mut self,
        palette: Palette,
        mode: ThemeMode,
        collapsed: bool,
        window: &Window,
        cx: &mut Context<AppView>,
    ) -> AnyElement {
        // Whisper 的三个下拉菜单与 AI 的视觉校验下拉菜单共用三等分列宽。
        let select_width = equal_column_width(window, !collapsed, 3, 12.);
        for select in [
            &self.whisper_model_select,
            &self.whisper_language_select,
            &self.whisper_device_select,
            &self.ai_visual_select,
        ] {
            select.update(cx, |select, cx| select.set_width(select_width, cx));
        }

        let mut page = h_flex().size_full();
        if !collapsed {
            page = page.child(page_nav(
                &NAV,
                self.sections.selected,
                palette,
                mode.is_dark(),
                cx,
                |this, index, cx| this.settings.sections.select(index, cx),
            ));
        }
        page.child(page_body(
            "settings-body",
            &self.sections,
            [
                self.tools_section(palette),
                self.whisper_section(palette),
                self.ai_section(palette),
                self.save_section(palette),
            ],
        ))
        .into_any_element()
    }

    fn tools_section(&self, palette: Palette) -> AnyElement {
        section(
            "外部工具",
            "所需的外部工具会优先从环境变量中自动读取，亦可在下方手动重新指定",
            palette,
        )
        .child(
            div()
                .mt(px(BLOCK_GAP_FIRST))
                .child(tool_field(&self.ffmpeg, palette)),
        )
        .child(
            div()
                .mt(px(BLOCK_GAP))
                .child(tool_field(&self.ffprobe, palette)),
        )
        .child(
            div()
                .mt(px(BLOCK_GAP))
                .child(tool_field(&self.mediainfo, palette)),
        )
        .child(
            div()
                .mt(px(BLOCK_GAP))
                .child(tool_field(&self.whisper, palette)),
        )
        .child(
            div()
                .mt(px(BLOCK_GAP))
                .child(tool_field(&self.ytdlp, palette)),
        )
        .child(
            div()
                .mt(px(BLOCK_GAP))
                .child(tool_field(&self.node, palette)),
        )
        .into_any_element()
    }

    fn whisper_section(&self, palette: Palette) -> AnyElement {
        let selects: [(&str, &Entity<GradientSelect>); 3] = [
            ("模型", &self.whisper_model_select),
            ("语言", &self.whisper_language_select),
            ("设备", &self.whisper_device_select),
        ];

        let mut row = h_flex().mt(px(BLOCK_GAP_FIRST)).gap(px(12.));
        for (label, control) in selects {
            row = row.child(select_field(label, palette, control.clone()));
        }

        section(
            "Whisper 参数",
            "音频转文字由本机的 Whisper-Server 完成，首次使用某个模型时服务端会自动下载权重",
            palette,
        )
        .child(row)
        .into_any_element()
    }

    fn ai_section(&self, palette: Palette) -> AnyElement {
        section(
            "AI 模型",
            "总结会调用 OpenAI 兼容的 chat/completions 接口，地址里不要漏掉服务商要求的路径前缀 (如 /v1)；「视觉校验」按转写时点抽帧查看画面，需要当前模型支持图片输入",
            palette,
        )
        .child(
            div()
                .mt(px(BLOCK_GAP_FIRST))
                .child(field_column("API 地址", palette, self.ai_base_url.clone())),
        )
        .child(
            h_flex()
                .mt(px(BLOCK_GAP))
                .gap(px(12.))
                .child(field_column("API Key", palette, self.ai_key.clone()))
                .child(field_column("模型", palette, self.ai_model.clone()))
                .child(field_column(
                    "视觉校验",
                    palette,
                    self.ai_visual_select.clone(),
                )),
        )
        .child(
            div()
                .mt(px(BLOCK_GAP))
                .child(field_column("提示词", palette, self.ai_prompt.clone())),
        )
        .into_any_element()
    }

    fn save_section(&self, palette: Palette) -> AnyElement {
        section(
            "保存",
            "配置保存目录由启动参数控制，下载与转换保存目录可留空",
            palette,
        )
        // 配置目录由启动参数决定，只读展示；下载目录才是可改的。
        .child(
            div().mt(px(BLOCK_GAP_FIRST)).child(field_column(
                "配置保存目录",
                palette,
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(self.config_dir_field.clone()),
                    )
                    .child(self.config_dir_open.clone()),
            )),
        )
        .child(
            div().mt(px(BLOCK_GAP)).child(field_column(
                "下载保存目录",
                palette,
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(self.downloads_dir.clone()),
                    )
                    .child(self.downloads_dir_browse.clone()),
            )),
        )
        .child(
            div().mt(px(BLOCK_GAP)).child(field_column(
                "转换保存目录",
                palette,
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().min_w(px(0.)).child(self.convert_dir.clone()))
                    .child(self.convert_dir_browse.clone()),
            )),
        )
        .into_any_element()
    }
}

impl AppView {
    /// 「打开」：在资源管理器里打开配置目录。
    ///
    /// 目录只在保存配置时才会创建，所以先补一次 `create_dir_all` 再打开。
    pub(crate) fn open_config_dir(&mut self, cx: &mut Context<Self>) {
        let dir = self.config.dir.clone();
        if std::fs::create_dir_all(&dir).is_err() || !dir.is_dir() {
            self.set_status(format!("无法打开配置目录 {}", dir.display()), cx);
            return;
        }
        cx.open_with_system(&dir);
        self.set_status(format!("已打开配置目录 {}", dir.display()), cx);
    }

    /// 下拉菜单回调：按选项下标回写配置。
    pub(crate) fn set_whisper_index(
        &mut self,
        choice: WhisperChoice,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let value = match choice {
            WhisperChoice::Model => WHISPER_MODELS.get(index).copied(),
            WhisperChoice::Language => WHISPER_LANGUAGES.get(index).copied(),
            WhisperChoice::Device => WHISPER_DEVICES.get(index).copied(),
        };
        if let Some(value) = value {
            self.set_whisper_choice(choice, value, cx);
        }
    }

    fn set_whisper_choice(&mut self, choice: WhisperChoice, value: &str, cx: &mut Context<Self>) {
        let slot = match choice {
            WhisperChoice::Model => &mut self.config.whisper.model,
            WhisperChoice::Language => &mut self.config.whisper.language,
            WhisperChoice::Device => &mut self.config.whisper.device,
        };
        if slot == value {
            return;
        }
        *slot = value.to_string();
        let message = match choice {
            WhisperChoice::Model => format!("Whisper 模型已设为 {value}"),
            WhisperChoice::Language => format!("Whisper 语言已设为 {value}"),
            WhisperChoice::Device => format!("Whisper 设备已设为 {value}"),
        };
        self.save_config_now(message, cx);
    }

    pub(crate) fn on_ai_field_edited(
        &mut self,
        key: &'static str,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let value = text.trim().to_string();
        let slot = match key {
            "base_url" => &mut self.config.ai.base_url,
            "api_key" => &mut self.config.ai.api_key,
            "model" => &mut self.config.ai.model,
            "prompt" => &mut self.config.ai.prompt,
            _ => return,
        };
        if *slot == value {
            return;
        }
        *slot = value;
        self.schedule_config_save("AI 设置已保存", cx);
    }

    pub(crate) fn set_visual_check_index(&mut self, index: usize, cx: &mut Context<Self>) {
        let mode = VisualCheckMode::from_index(index);
        if self.config.ai.visual_check == mode {
            return;
        }
        self.config.ai.visual_check = mode;
        let label = VISUAL_CHECK_LABELS
            .get(index)
            .copied()
            .unwrap_or(VISUAL_CHECK_LABELS[0]);
        self.save_config_now(format!("视觉校验已设为「{label}」"), cx);
    }

    pub(crate) fn on_downloads_dir_edited(&mut self, text: String, cx: &mut Context<Self>) {
        let value = text.trim();
        let stored = if value.is_empty() {
            None
        } else {
            Some(value.to_string())
        };
        if self.config.downloads_dir == stored {
            return;
        }
        self.config.downloads_dir = stored;
        let message = match value.is_empty() {
            true => "下载保存目录已恢复默认".to_string(),
            false => format!("下载保存目录已设为 {value}"),
        };
        self.schedule_config_save(message, cx);
    }

    pub(crate) fn on_convert_dir_edited(&mut self, text: String, cx: &mut Context<Self>) {
        let value = text.trim();
        let stored = if value.is_empty() {
            None
        } else {
            Some(value.to_string())
        };
        if self.config.convert_dir == stored {
            return;
        }
        // 转换页的输出框如果还停在旧默认值上，就跟着新设置走；用户自己改过的路径保持不动。
        let previous_default = self.config.convert_dir().display().to_string();
        self.config.convert_dir = stored;
        let new_default = self.config.convert_dir().display().to_string();
        // 具体判断与写入都交给转换页：「输出目录」的归属权不在设置页。
        if self.convert.output_follows_default(&previous_default, cx) {
            let new_default = new_default.clone();
            cx.spawn(async move |this, cx| {
                this.update_in(cx, |this, window, cx| {
                    this.convert.set_output_dir_text(&new_default, window, cx);
                })
                .ok();
            })
            .detach();
        }
        let message = match value.is_empty() {
            true => "转换保存目录已恢复默认".to_string(),
            false => format!("转换保存目录已设为 {value}"),
        };
        self.schedule_config_save(message, cx);
    }

    pub(crate) fn browse_convert_dir(&mut self, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(SharedString::from("选择转换保存目录")),
        };
        let receiver = cx.prompt_for_paths(options);
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(path) = paths.into_iter().next()
            {
                let text = path.display().to_string();
                this.update_in(cx, |this, window, cx| {
                    let previous_default = this.config.convert_dir().display().to_string();
                    this.config.convert_dir = Some(text.clone());
                    let input = field_input(&this.settings.convert_dir, cx);
                    input.update(cx, |state, cx| state.set_value(text.clone(), window, cx));
                    if this.convert.output_follows_default(&previous_default, cx) {
                        this.convert.set_output_dir_text(&text, window, cx);
                    }
                    this.save_config_now(format!("转换保存目录已设为 {text}"), cx);
                })
                .ok();
            }
        })
        .detach();
    }

    pub(crate) fn browse_downloads_dir(&mut self, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(SharedString::from("选择下载保存目录")),
        };
        let receiver = cx.prompt_for_paths(options);
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await
                && let Some(path) = paths.into_iter().next()
            {
                let text = path.display().to_string();
                this.update_in(cx, |this, window, cx| {
                    this.config.downloads_dir = Some(text.clone());
                    let input = field_input(&this.settings.downloads_dir, cx);
                    input.update(cx, |state, cx| state.set_value(text.clone(), window, cx));
                    this.save_config_now(format!("下载保存目录已设为 {text}"), cx);
                })
                .ok();
            }
        })
        .detach();
    }
}

#[derive(Clone, Copy)]
pub(crate) enum WhisperChoice {
    Model,
    Language,
    Device,
}

/// 一套组合：`text_sm` 标签 + 样式库的双层边框输入框 + 两个渐变描边按钮。
///
/// 输入框自己管高度与聚焦环，总高与同尺寸的渐变描边按钮齐平 (Medium 都是 34px)。
fn tool_field(field: &ToolField, palette: Palette) -> AnyElement {
    v_flex()
        .w_full()
        .gap(px(4.))
        .child(
            div()
                .text_sm()
                .text_color(palette.text)
                .child(format!("{} 路径", field.tool.label())),
        )
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(8.))
                .child(div().flex_1().min_w(px(0.)).child(field.field.clone()))
                .child(field.browse.clone())
                .child(field.auto_button.clone()),
        )
        .into_any_element()
}

/// 定宽列：标签在上、控件在下；控件自己带宽度 (三等分的下拉菜单)，不参与等分。
fn select_field(label: &'static str, palette: Palette, control: impl IntoElement) -> AnyElement {
    v_flex()
        .gap(px(4.))
        .child(div().text_sm().text_color(palette.text).child(label))
        .child(control)
        .into_any_element()
}
