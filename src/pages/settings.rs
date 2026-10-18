//! 设置界面：左侧导航 + 右侧主体。
//!
//! 导航条目的标题与主体标题同一套文案：外部工具、Whisper 参数、AI 模型、保存。
//! 四节都是滚动容器的直接子元素，点导航项就按子元素下标滚到对应一节；
//! 导航、右栏滚动容器与每一节的骨架都与下载页共用 `pages` 里的同一套构件。

use crate::app::{AppView, ToolField, field_input, field_text};
use crate::config::{
    WHISPER_DEVICE_KEY, WHISPER_DEVICES, WHISPER_LANGUAGE_KEY, WHISPER_LANGUAGES,
    WHISPER_MODEL_KEY, WHISPER_MODELS,
};
use crate::pages::{Nav, equal_column_width, field_column, page_body, page_nav, section};
use crate::theme::Palette;
use gpui_kit::component::{Size, h_flex, v_flex};
use gpui_kit::*;
use gpui_kit_skeuomorph::gradient_select;

/// 导航条目与右栏四节一一对应，文案是同一套说法。
const NAV: Nav = Nav::new(
    "settings-nav",
    "设置导航",
    &["外部工具", "Whisper 参数", "AI 模型", "保存"],
);

impl AppView {
    pub(crate) fn settings_page(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let collapsed = self.nav_collapsed(cx);
        // 三个下拉菜单三等分一行：两道 12px 间隙由等分算法扣掉。
        let select_width = equal_column_width(window, !collapsed, 3, 12.);

        let mut page = h_flex().size_full();
        if !collapsed {
            page = page.child(page_nav(
                &NAV,
                self.settings_sections.selected,
                self.palette,
                self.mode.is_dark(),
                cx,
                |this, index, cx| this.settings_sections.select(index, cx),
            ));
        }
        page.child(page_body(
            "settings-body",
            &self.settings_sections,
            [
                self.tools_section(),
                self.whisper_section(select_width, cx),
                self.ai_section(),
                self.save_section(),
            ],
        ))
        .into_any_element()
    }

    fn tools_section(&self) -> AnyElement {
        let palette = self.palette;
        section(
            "外部工具",
            "所需的外部工具会优先从环境变量中自动读取，亦可在下方手动重新指定",
            palette,
        )
        .child(div().mt(px(12.)).child(tool_field(&self.ffmpeg, palette)))
        .child(div().mt(px(8.)).child(tool_field(&self.ffprobe, palette)))
        .child(div().mt(px(8.)).child(tool_field(&self.mediainfo, palette)))
        .child(div().mt(px(8.)).child(tool_field(&self.whisper, palette)))
        .child(div().mt(px(8.)).child(tool_field(&self.ytdlp, palette)))
        .child(div().mt(px(8.)).child(tool_field(&self.deno, palette)))
        .into_any_element()
    }

    fn whisper_section(&self, select_width: Pixels, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let selects: [(&str, &str, &[&str], &str); 3] = [
            ("模型", WHISPER_MODEL_KEY, &WHISPER_MODELS, "选择模型"),
            ("语言", WHISPER_LANGUAGE_KEY, &WHISPER_LANGUAGES, "选择语言"),
            ("设备", WHISPER_DEVICE_KEY, &WHISPER_DEVICES, "选择设备"),
        ];

        let mut row = h_flex().mt(px(12.)).gap(px(12.));
        for (label, key, options, placeholder) in selects {
            let control = gradient_select(
                &self.download_buttons,
                &self.download_selects,
                key,
                options,
                placeholder,
                select_width,
                Size::Medium,
                false,
                cx,
            );
            row = row.child(select_field(label, palette, control));
        }

        section(
            "Whisper 参数",
            "音频转文字由本机的 Whisper-Server 完成，首次使用某个模型时服务端会自动下载权重",
            palette,
        )
        .child(row)
        .into_any_element()
    }

    fn ai_section(&self) -> AnyElement {
        let palette = self.palette;
        section(
            "AI 模型",
            "总结会调用 OpenAI 兼容的 chat/completions 接口，地址里不要漏掉服务商要求的路径前缀 (如 /v1)",
            palette,
        )
        .child(
            div()
                .mt(px(12.))
                .child(field_column("API 地址", palette, self.ai_base_url.clone())),
        )
        .child(
            h_flex()
                .mt(px(8.))
                .gap(px(12.))
                .child(field_column("API Key", palette, self.ai_key.clone()))
                .child(field_column("模型", palette, self.ai_model.clone())),
        )
        .child(
            div()
                .mt(px(8.))
                .child(field_column("提示词", palette, self.ai_prompt.clone())),
        )
        .into_any_element()
    }

    fn save_section(&self) -> AnyElement {
        let palette = self.palette;
        section(
            "保存",
            "配置保存目录由启动参数控制，下载与转换保存目录可留空",
            palette,
        )
        // 配置目录由启动参数决定，只读展示；下载目录才是可改的。
        .child(
            div().mt(px(12.)).child(field_column(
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
            div().mt(px(8.)).child(field_column(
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
            div().mt(px(8.)).child(field_column(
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

    /// 三个下拉菜单的变化都落在共享状态实体上，这里把它回写成配置。
    pub(crate) fn sync_whisper_selects(&mut self, cx: &mut Context<Self>) {
        let (model, language, device) = {
            let state = self.download_selects.read(cx);
            (
                state
                    .selected(WHISPER_MODEL_KEY)
                    .and_then(|index| WHISPER_MODELS.get(index).copied()),
                state
                    .selected(WHISPER_LANGUAGE_KEY)
                    .and_then(|index| WHISPER_LANGUAGES.get(index).copied()),
                state
                    .selected(WHISPER_DEVICE_KEY)
                    .and_then(|index| WHISPER_DEVICES.get(index).copied()),
            )
        };
        if let Some(model) = model {
            self.set_whisper_choice(WhisperChoice::Model, model, cx);
        }
        if let Some(language) = language {
            self.set_whisper_choice(WhisperChoice::Language, language, cx);
        }
        if let Some(device) = device {
            self.set_whisper_choice(WhisperChoice::Device, device, cx);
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
        self.config.save();
        let message = match choice {
            WhisperChoice::Model => format!("Whisper 模型已设为 {value}"),
            WhisperChoice::Language => format!("Whisper 语言已设为 {value}"),
            WhisperChoice::Device => format!("Whisper 设备已设为 {value}"),
        };
        self.set_status(message, cx);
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
        self.config.save();
        self.set_status("AI 设置已保存", cx);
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
        self.config.save();
        let message = match value.is_empty() {
            true => "下载保存目录已恢复默认".to_string(),
            false => format!("下载保存目录已设为 {value}"),
        };
        self.set_status(message, cx);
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
        self.config.save();
        let new_default = self.config.convert_dir().display().to_string();
        let current = field_text(&self.convert_output, cx).trim().to_string();
        let follow = !self.convert_running
            && !self.convert_source_mode
            && (current.is_empty() || current == previous_default);
        if follow {
            cx.spawn(async move |this, cx| {
                this.update_in(cx, |this, window, cx| {
                    let input = field_input(&this.convert_output, cx);
                    input.update(cx, |state, cx| {
                        state.set_value(new_default.clone(), window, cx);
                    });
                })
                .ok();
            })
            .detach();
        }
        let message = match value.is_empty() {
            true => "转换保存目录已恢复默认".to_string(),
            false => format!("转换保存目录已设为 {value}"),
        };
        self.set_status(message, cx);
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
                    this.config.save();
                    let input = field_input(&this.convert_dir, cx);
                    input.update(cx, |state, cx| state.set_value(text.clone(), window, cx));
                    if !this.convert_running && !this.convert_source_mode {
                        let current = field_text(&this.convert_output, cx).trim().to_string();
                        if current.is_empty() || current == previous_default {
                            let output = field_input(&this.convert_output, cx);
                            output.update(cx, |state, cx| {
                                state.set_value(text.clone(), window, cx);
                            });
                        }
                    }
                    this.set_status(format!("转换保存目录已设为 {text}"), cx);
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
                    this.config.save();
                    let input = field_input(&this.downloads_dir, cx);
                    input.update(cx, |state, cx| state.set_value(text.clone(), window, cx));
                    this.set_status(format!("下载保存目录已设为 {text}"), cx);
                })
                .ok();
            }
        })
        .detach();
    }
}

#[derive(Clone, Copy)]
enum WhisperChoice {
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
fn select_field(label: &'static str, palette: Palette, control: AnyElement) -> AnyElement {
    v_flex()
        .gap(px(4.))
        .child(div().text_sm().text_color(palette.text).child(label))
        .child(control)
        .into_any_element()
}
