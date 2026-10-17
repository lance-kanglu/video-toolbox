//! 设置界面：左侧导航 + 右侧主体。
//!
//! 导航条目的标题与主体标题同一套文案：外部工具、Whisper 参数、AI 模型、下载。
//! 四节都是滚动容器的直接子元素，点导航项就按子元素下标滚到对应一节。

use crate::app::{AppView, ToolField, field_input};
use crate::config::{
    WHISPER_DEVICE_KEY, WHISPER_DEVICES, WHISPER_LANGUAGE_KEY, WHISPER_LANGUAGES,
    WHISPER_MODEL_KEY, WHISPER_MODELS,
};
use crate::pages::{NAV_WIDTH, nav_entry, section_desc, section_title, side_nav};
use crate::theme::Palette;
use gpui_kit::component::{Size, h_flex, v_flex};
use gpui_kit::*;
use gpui_kit_skeuomorph::gradient_select;

/// 相邻两节之间的留白。
const SECTION_GAP: f32 = 24.;

const SECTIONS: [&str; 4] = ["外部工具", "Whisper 参数", "AI 模型", "保存"];

impl AppView {
    pub(crate) fn settings_page(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        // 三个下拉菜单三等分一行：内容区减去导航与左右留白，再扣掉两道 12px 间隙。
        let content_width = window.viewport_size().width - px(NAV_WIDTH) - px(20.) - px(16.);
        let select_width = ((content_width - px(24.)) / 3.).max(px(120.));

        h_flex()
            .size_full()
            .child(self.settings_nav(cx))
            .child(
                v_flex()
                    .id("settings-body")
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.settings_scroll)
                    .pl(px(20.))
                    .pr(px(16.))
                    .py(px(16.))
                    .gap(px(SECTION_GAP))
                    // 每节都是滚动容器的直接子元素：scroll_to_top_of_item 才能按下标定位。
                    .child(self.tools_section())
                    .child(self.whisper_section(select_width, cx))
                    .child(self.ai_section())
                    .child(self.download_section()),
            )
            .into_any_element()
    }

    fn settings_nav(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = self.palette;
        let mut entries = Vec::new();
        for (index, title) in SECTIONS.into_iter().enumerate() {
            entries.push(nav_entry(
                "settings-nav",
                index,
                title,
                palette,
                index == self.settings_section,
                cx,
                move |this, cx| this.select_settings_section(index, cx),
            ));
        }

        side_nav("设置导航", palette, self.mode.is_dark(), entries)
    }

    fn tools_section(&self) -> AnyElement {
        let palette = self.palette;
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(section_title("外部工具", palette))
            .child(section_desc(
                "所需的外部工具会优先从环境变量中自动读取，亦可在下方手动重新指定",
                palette,
            ))
            .child(div().mt(px(12.)).child(tool_field(&self.ffmpeg, palette)))
            .child(div().mt(px(8.)).child(tool_field(&self.ffprobe, palette)))
            .child(div().mt(px(8.)).child(tool_field(&self.mediainfo, palette)))
            .child(div().mt(px(8.)).child(tool_field(&self.whisper, palette)))
            .child(div().mt(px(8.)).child(tool_field(&self.ytdlp, palette)))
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

        v_flex()
            .w_full()
            .gap(px(6.))
            .child(section_title("Whisper 参数", palette))
            .child(section_desc(
                "音频转文字由本机的 Whisper-Server 完成，首次使用某个模型时服务端会自动下载权重",
                palette,
            ))
            .child(row)
            .into_any_element()
    }

    fn ai_section(&self) -> AnyElement {
        let palette = self.palette;
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(section_title("AI 模型", palette))
            .child(section_desc(
                "总结会调用 OpenAI 兼容的 chat/completions 接口，地址里不要漏掉服务商要求的路径前缀 (如 /v1)",
                palette,
            ))
            .child(
                div()
                    .mt(px(12.))
                    .child(input_field("API 地址", palette, self.ai_base_url.clone())),
            )
            .child(
                h_flex()
                    .mt(px(8.))
                    .gap(px(12.))
                    .child(input_field("API Key", palette, self.ai_key.clone()))
                    .child(input_field("模型", palette, self.ai_model.clone())),
            )
            .child(
                div()
                    .mt(px(8.))
                    .child(input_field("提示词", palette, self.ai_prompt.clone())),
            )
            .into_any_element()
    }

    fn download_section(&self) -> AnyElement {
        let palette = self.palette;
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(section_title("保存", palette))
            .child(section_desc(
                "视频、音频、转写与总结按视频标题分目录存放，留空则保存到用户下载文件夹下的默认目录",
                palette,
            ))
            .child(
                div()
                    .mt(px(12.))
                    .child(
                        v_flex()
                            .w_full()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(palette.text)
                                    .child("下载保存目录"),
                            )
                            .child(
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
                            ),
                    ),
            )
            .into_any_element()
    }

    /// 点导航项：记住选中项，并把右栏滚到对应一节的首部。
    pub(crate) fn select_settings_section(&mut self, index: usize, cx: &mut Context<Self>) {
        self.settings_section = index;
        self.settings_scroll.scroll_to_top_of_item(index);
        cx.notify();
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

fn input_field(
    label: &'static str,
    palette: Palette,
    field: Entity<gpui_kit_skeuomorph::DoubleBorderInput>,
) -> AnyElement {
    v_flex()
        .flex_1()
        .min_w(px(0.))
        .gap(px(4.))
        .child(div().text_sm().text_color(palette.text).child(label))
        .child(field)
        .into_any_element()
}

fn select_field(label: &'static str, palette: Palette, control: AnyElement) -> AnyElement {
    v_flex()
        .gap(px(4.))
        .child(div().text_sm().text_color(palette.text).child(label))
        .child(control)
        .into_any_element()
}
