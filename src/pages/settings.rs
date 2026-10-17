//! 设置界面：左侧导航 + 右侧主体。
//!
//! 导航条目的标题与主体标题同一套文案：外部工具、Whisper 参数、AI 模型、下载。
//! 四节按顺序排在同一条滚动列里，后续再新增分类时只要往两边各加一条。

use crate::app::{AppView, ToolField, field_input};
use crate::config::{WHISPER_DEVICES, WHISPER_LANGUAGES, WHISPER_MODELS};
use crate::pages::{section_desc, section_title};
use crate::theme::Palette;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use gpui_kit_skeuomorph::GradientSelect;

/// 深色导航底色：比内容区的 #262626 再暗一档，与 demo 的侧栏一致。
const NAV_BG_DARK: u32 = 0x232323;
/// 相邻两节之间的留白。
const SECTION_GAP: f32 = 24.;
const SECTIONS: [&str; 4] = ["外部工具", "Whisper 参数", "AI 模型", "下载"];

impl AppView {
    pub(crate) fn settings_page(&self, _window: &Window, _cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .size_full()
            .child(self.settings_nav())
            .child(
                div()
                    .id("settings-body")
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.settings_scroll)
                    .pl(px(20.))
                    .pr(px(16.))
                    .py(px(16.))
                    .child(
                        v_flex()
                            .w_full()
                            .gap(px(SECTION_GAP))
                            .child(self.tools_section())
                            .child(self.whisper_section())
                            .child(self.ai_section())
                            .child(self.download_section()),
                    ),
            )
            .into_any_element()
    }

    fn settings_nav(&self) -> AnyElement {
        let palette = self.palette;
        let background: Hsla = if self.mode.is_dark() {
            rgb(NAV_BG_DARK).into()
        } else {
            palette.muted_bg
        };
        v_flex()
            .w(px(208.))
            .h_full()
            .flex_shrink_0()
            .bg(background)
            .border_r_1()
            .border_color(palette.border)
            .child(
                div()
                    .px(px(16.))
                    .pt(px(16.))
                    .pb(px(6.))
                    .text_base()
                    .font_weight(FontWeight::BOLD)
                    .text_color(palette.text)
                    .child("设置导航"),
            )
            .child(
                v_flex()
                    .flex_1()
                    .px(px(8.))
                    .pb(px(10.))
                    .gap(px(2.))
                    .children(SECTIONS.into_iter().map(|title| nav_entry(title, palette))),
            )
            .into_any_element()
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
            .child(div().mt(px(12.)).child(tool_field(&self.ffprobe, palette)))
            .child(div().mt(px(8.)).child(tool_field(&self.mediainfo, palette)))
            .child(div().mt(px(8.)).child(tool_field(&self.whisper, palette)))
            .into_any_element()
    }

    fn whisper_section(&self) -> AnyElement {
        let palette = self.palette;
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(section_title("Whisper 参数", palette))
            .child(section_desc(
                "音频转文字由本机的 Whisper-Server 完成；首次使用某个模型时服务端会自动下载权重",
                palette,
            ))
            .child(
                h_flex()
                    .mt(px(12.))
                    .gap(px(12.))
                    .child(select_field(
                        "模型",
                        palette,
                        self.whisper_model.clone(),
                    ))
                    .child(select_field(
                        "语言",
                        palette,
                        self.whisper_language.clone(),
                    ))
                    .child(select_field(
                        "设备",
                        palette,
                        self.whisper_device.clone(),
                    )),
            )
            .into_any_element()
    }

    fn ai_section(&self) -> AnyElement {
        let palette = self.palette;
        v_flex()
            .w_full()
            .gap(px(6.))
            .child(section_title("AI 模型", palette))
            .child(section_desc(
                "总结会调用 OpenAI 兼容的 chat/completions 接口；地址里不要漏掉服务商要求的路径前缀 (如 /v1)",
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
            .child(section_title("下载", palette))
            .child(section_desc(
                "视频、音频、转写与总结按视频标题分目录存放；留空则使用默认目录",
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
                                    .child("下载目录"),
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

    // —— 下拉菜单与输入框的回写 ——

    pub(crate) fn set_whisper_model(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(model) = WHISPER_MODELS.get(index).copied() else {
            return;
        };
        self.set_whisper_choice(WhisperChoice::Model, model, cx);
    }

    pub(crate) fn set_whisper_language(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(language) = WHISPER_LANGUAGES.get(index).copied() else {
            return;
        };
        self.set_whisper_choice(WhisperChoice::Language, language, cx);
    }

    pub(crate) fn set_whisper_device(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(device) = WHISPER_DEVICES.get(index).copied() else {
            return;
        };
        self.set_whisper_choice(WhisperChoice::Device, device, cx);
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
            true => "下载目录已恢复默认".to_string(),
            false => format!("下载目录已设为 {value}"),
        };
        self.set_status(message, cx);
    }

    pub(crate) fn browse_downloads_dir(&mut self, cx: &mut Context<Self>) {
        let options = PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(SharedString::from("选择下载目录")),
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
                    this.set_status(format!("下载目录已设为 {text}"), cx);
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

fn select_field(
    label: &'static str,
    palette: Palette,
    select: Entity<GradientSelect>,
) -> AnyElement {
    v_flex()
        .gap(px(4.))
        .child(div().text_sm().text_color(palette.text).child(label))
        .child(select)
        .into_any_element()
}

/// 导航当前项：参考 demo 的中性 accent 观感，只靠字重与文字色区分。
///
/// 不染 primary、也不铺背景：默认主题里 accent 与导航底色同值，铺了也看不出差别。
fn nav_entry(label: &'static str, palette: Palette) -> AnyElement {
    div()
        .h(px(32.))
        .w_full()
        .flex()
        .items_center()
        .px(px(12.))
        .rounded(palette.radius)
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.accent_foreground)
        .child(label)
        .into_any_element()
}
