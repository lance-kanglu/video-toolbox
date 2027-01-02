//! 用户配置：外部工具路径、下载目录、Whisper 参数与 AI 模型。
//!
//! 默认落在 `%APPDATA%\video-toolbox\config.json`；启动参数 `--config-dir <目录>` 可以
//! 把这一次运行的配置换到别处，调试与截图核对时用它避开真实配置。
//!
//! 文件里的每个字段都有 `#[serde(default)]`：缺字段或旧版本的配置照样能读，坏掉的
//! 单个字段退回默认值也不会把整份配置废掉。外部工具路径为 `null` 表示跟随自动检测
//! (环境变量 → PATH)，这样升级或换机之后不会拿着一条已经失效的旧路径。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// 改配置目录的启动参数。
pub const CONFIG_DIR_ARG: &str = "--config-dir";
const FILE_NAME: &str = "config.json";
/// 当前配置 schema 版本；改字段时递增，并在 [`ConfigFile::migrate`] 里逐级迁移。
const CONFIG_VERSION: u32 = 3;

/// Whisper 的转写参数：模型、语言、设备与本地服务端口。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct WhisperConfig {
    pub model: String,
    /// `auto` 表示不传 `language`，由服务端自动检测。
    pub language: String,
    pub device: String,
    pub port: u16,
}

impl Default for WhisperConfig {
    fn default() -> Self {
        Self {
            model: "small".to_string(),
            language: "auto".to_string(),
            device: "auto".to_string(),
            port: 8000,
        }
    }
}

/// 「Whisper 参数」下拉菜单的选项；第一项都是默认值。
pub const WHISPER_MODELS: [&str; 6] = [
    "tiny",
    "base",
    "small",
    "medium",
    "large-v3",
    "distil-large-v3",
];
pub const WHISPER_LANGUAGES: [&str; 4] = ["auto", "zh", "en", "ja"];
pub const WHISPER_DEVICES: [&str; 3] = ["auto", "cpu", "cuda"];

impl WhisperConfig {
    /// 选项在对应下拉菜单里的下标；配置里存的是选项文字本身。
    fn index_of(options: &[&str], value: &str, fallback: usize) -> usize {
        options
            .iter()
            .position(|option| *option == value.trim())
            .unwrap_or(fallback)
    }

    pub fn model_index(&self) -> usize {
        Self::index_of(&WHISPER_MODELS, &self.model, 2)
    }

    pub fn language_index(&self) -> usize {
        Self::index_of(&WHISPER_LANGUAGES, &self.language, 0)
    }

    pub fn device_index(&self) -> usize {
        Self::index_of(&WHISPER_DEVICES, &self.device, 0)
    }
}

/// 视觉校验的三种模式。
///
/// 序列化用 `off` / `full_download` / `force`；反序列化同时接受旧版的布尔值：
/// `false` 对应关闭、`true` 对应强制启用，保证 v2 配置能直接读进来。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Default)]
pub enum VisualCheckMode {
    /// 不启用视觉校验。
    #[default]
    #[serde(rename = "off")]
    Off,
    /// 只有任务下载或记录里已有视频时才启用。
    #[serde(rename = "full_download")]
    FullDownload,
    /// 总是启用；必要时自动补下视频。
    #[serde(rename = "force")]
    Force,
}

impl<'de> Deserialize<'de> for VisualCheckMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct ModeVisitor;

        impl<'de> serde::de::Visitor<'de> for ModeVisitor {
            type Value = VisualCheckMode;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("off / full_download / force 或旧版布尔值")
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
                Ok(if value {
                    VisualCheckMode::Force
                } else {
                    VisualCheckMode::Off
                })
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                match value.trim().to_ascii_lowercase().as_str() {
                    "off" | "false" | "0" => Ok(VisualCheckMode::Off),
                    "full_download" | "full-download" | "fulldownload" | "完整下载时启用" => {
                        Ok(VisualCheckMode::FullDownload)
                    }
                    "force" | "true" | "1" | "强制启用" => Ok(VisualCheckMode::Force),
                    other => Err(E::unknown_variant(
                        other,
                        &["off", "full_download", "force"],
                    )),
                }
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                Ok(if value == 0 {
                    VisualCheckMode::Off
                } else {
                    VisualCheckMode::Force
                })
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                Ok(if value == 0 {
                    VisualCheckMode::Off
                } else {
                    VisualCheckMode::Force
                })
            }
        }

        deserializer.deserialize_any(ModeVisitor)
    }
}

/// 「视觉校验」下拉菜单的选项；顺序与下标一一对应，第一项是默认值。
pub const VISUAL_CHECK_LABELS: [&str; 3] = ["关闭", "完整下载时启用", "强制启用"];

impl VisualCheckMode {
    pub fn index(self) -> usize {
        match self {
            Self::Off => 0,
            Self::FullDownload => 1,
            Self::Force => 2,
        }
    }

    pub fn from_index(index: usize) -> Self {
        match index {
            1 => Self::FullDownload,
            2 => Self::Force,
            _ => Self::Off,
        }
    }

    /// 已经确定当前任务是否有视频可用后，这一模式是否真的启用视觉校验。
    pub fn enabled(self, video_available: bool) -> bool {
        match self {
            Self::Off => false,
            Self::FullDownload => video_available,
            Self::Force => true,
        }
    }
}

/// 总结用的 OpenAI 兼容接口。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AiConfig {
    /// 接口根地址；不含 `/chat/completions` 时由 [`Self::chat_endpoint`] 补上。
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub temperature: f32,
    /// 系统提示词，界面上可改。
    pub prompt: String,
    /// 总结时按转写时点抽帧做视觉校验的模式。
    pub visual_check: VisualCheckMode,
}

/// 默认提示词：让模型输出便于直接渲染的 Markdown 课堂笔记。
pub const DEFAULT_SUMMARY_PROMPT: &str = "你是一名优秀的名校大学生，你极为擅长在听课时抓住重点，\
以简明扼要的笔记反映听课的内容，让没听过课的人，甚至是别的专业的人都能一眼看懂。\
请阅读用户给出的视频课程转写文字，输出一份结构清晰的 Markdown 课堂笔记。要求：\
只依据转写文字，不编造原文没有的信息；保留专有名词与数字；\
使用从二级开始的标题与多层级的有序列表组织内容，有序列表恰当设置层级，\
不要为了多层级而多层级，不要重复标题的内容；\
只有顶级的有序列表项目以句号结尾，其余以分号结尾；\
若一个有序列表子项目是一个顶级项目递归后的最后一个子项目，则其还是以句号结尾；\
当有序列表的一个项目有下级时，其必须以冒号结尾；\
使用中文双引号时，使用方角引号「」，使用中文单引号时，也使用方角引号『』；\
使用圆括号时，使用半角括号 ()，并且在半角左括号左边添加空格，在半角右括号右边添加空格，\
除非半角左括号左边是句首或左边有其他全角标点符号，\
以及除非半角右括号右边是句尾或右边有其他标点符号；\
英文、阿拉伯数字与中文汉字之间要空格；不要输出 Markdown 代码块包裹整篇总结。";

/// 历史上两个公开过的默认提示词：配置从旧版本升到 v2 时，只有仍等于这两个
/// 默认值之一的提示词会被替换成新默认值，用户自己改过的提示词保持不动。
const LEGACY_DEFAULT_PROMPTS: [&str; 2] = [
    "你是一名专业的内容总结助手。请阅读用户给出的视频转写文字，\
输出一份结构清晰的 Markdown 总结：先用一句话概括主题，再按内容分点列出关键信息，最后给出结论。\
要求：只依据转写文字，不编造原文没有的信息；保留专有名词与数字；使用二级标题与无序列表组织内容；\
不要输出 Markdown 代码块包裹整篇总结。",
    "你是一名优秀的名校大学生，你极为擅长在听课时抓住重点，\
以简明扼要的笔记反映听课的内容，让没听过课的人，甚至是别的专业的人都能一眼看懂。\
请阅读用户给出的视频课程转写文字，输出一份结构清晰的 Markdown 课堂笔记。要求：\
只依据转写文字，不编造原文没有的信息；保留专有名词与数字；使用二级标题与有序列表组织内容；\
使用中文双引号时，使用方角引号「」，使用中文单引号时，也使用方角引号『』；\
使用圆括号时，使用半角括号 ()，并且在半角左括号前添加空格，在半角右括号后添加空格，\
除非左边是句首或左边有其他全角标点符号，以及除非右边是句尾或右边有其他标点符号；\
英文、阿拉伯数字与中文汉字之间要空格；不要输出 Markdown 代码块包裹整篇总结。",
];

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            base_url: "https://api.deepseek.com".to_string(),
            // 密钥绝不预填：用户自己的密钥只从本机 config.json 或「设置」进入。
            api_key: String::new(),
            model: "deepseek-chat".to_string(),
            temperature: 0.3,
            prompt: DEFAULT_SUMMARY_PROMPT.to_string(),
            visual_check: VisualCheckMode::Off,
        }
    }
}

impl AiConfig {
    /// `POST` 的完整地址。先 `trim`、砍掉所有尾部斜杠，已经贴了整条端点就原样用。
    pub fn chat_endpoint(&self) -> String {
        let base = self.base_url.trim().trim_end_matches('/');
        if base.ends_with("/chat/completions") {
            base.to_string()
        } else {
            format!("{base}/chat/completions")
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.api_key.trim().is_empty()
    }
}

#[derive(Clone)]
pub struct Config {
    pub dir: PathBuf,
    /// 读取时发现的问题；main 初始化日志后逐条写进去，别在 init 之前静默丢掉。
    pub load_warnings: Vec<String>,
    /// 只读：配置版本高于本程序，或原文件读不出来。此时拒绝 `save`，避免把新版本
    /// 字段抹掉、把版本号降级，或用默认值覆盖用户还没修好的原件。
    read_only: bool,
    pub ffmpeg: Option<String>,
    pub ffprobe: Option<String>,
    pub mediainfo: Option<String>,
    pub whisper_server: Option<String>,
    pub ytdlp: Option<String>,
    /// yt-dlp 解 YouTube 用的 JS 运行时 (Node.js)；`None` 表示跟随自动检测。
    pub node: Option<String>,
    /// 下载根目录；`None` 表示用 [`Self::downloads_dir`] 的默认值。
    pub downloads_dir: Option<String>,
    /// 转换输出的默认根目录；`None` 表示与下载保存目录的默认值一致。
    pub convert_dir: Option<String>,
    pub whisper: WhisperConfig,
    pub ai: AiConfig,
}

impl Config {
    /// 读取配置；目录或文件缺失、内容损坏都退回默认值。
    pub fn load() -> Self {
        let dir = config_dir_from_args(std::env::args().skip(1)).unwrap_or_else(default_dir);
        Self::load_from(dir)
    }

    fn load_from(dir: PathBuf) -> Self {
        let mut config = Self {
            dir,
            ..Default::default()
        };
        let path = config.path();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return config,
            Err(error) => {
                // 读不出来时不能拿默认值覆盖原件：先只读，等用户修好文件。
                config.read_only = true;
                config.load_warnings.push(format!(
                    "读取配置 {} 失败：{error}；本次使用默认配置，且不会写回原文件",
                    path.display()
                ));
                return config;
            }
        };

        // 连 JSON 对象都不是 (被截断、写坏、或者是别的形状)：把原件改名留档再按
        // 默认值启动。留档失败时保持只读，绝不覆盖用户唯一的一份原件。
        match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(value) if value.is_object() => {}
            _ => return config.after_corrupt_config(&path),
        }

        // 整份反序列化失败时退到逐字段读取：某个字段类型不对不该让其它设置一起复位。
        let file = match serde_json::from_str::<ConfigFile>(&text) {
            Ok(file) => file,
            Err(error) => {
                config.load_warnings.push(format!(
                    "配置文件有字段无法解析 ({error})；坏字段已退回默认值，其余设置照常读取"
                ));
                ConfigFile::salvage(&text)
            }
        };
        if file.version > CONFIG_VERSION {
            config.read_only = true;
            config.load_warnings.push(format!(
                "配置版本 {} 高于本程序支持的 {CONFIG_VERSION}；为避免丢失新版本的字段，本次运行不会写回 config.json",
                file.version
            ));
        }
        config.apply(ConfigFile::prepare(file));
        config.validate();
        config
    }

    /// 加载后的字段校验：手改 config.json 写进非法值时退回默认值，并留下提示。
    ///
    /// 端口 0、没有 scheme 的接口地址、越界的 temperature 都不会立刻报错，只会表现成
    /// 「莫名其妙的网络错误」；这里统一收口，别让坏值静默生效。
    fn validate(&mut self) {
        if self.whisper.port == 0 {
            self.whisper.port = WhisperConfig::default().port;
            self.load_warnings.push(format!(
                "Whisper 端口 0 无效，已退回默认 {}",
                self.whisper.port
            ));
        }

        if !crate::net::is_http_url(&self.ai.base_url) {
            let bad = self.ai.base_url.trim().to_string();
            self.ai.base_url = AiConfig::default().base_url;
            self.load_warnings.push(if bad.is_empty() {
                "AI 接口地址为空，已退回默认地址".to_string()
            } else {
                format!("AI 接口地址「{bad}」缺少 http(s):// 前缀，已退回默认地址")
            });
        }

        let temperature = self.ai.temperature;
        if !temperature.is_finite() || !(0.0..=2.0).contains(&temperature) {
            self.ai.temperature = AiConfig::default().temperature;
            self.load_warnings.push(format!(
                "AI temperature {temperature} 超出 0 ~ 2，已退回默认 {}",
                self.ai.temperature
            ));
        }
    }

    /// 损坏配置的统一收尾：留档成功就按默认值继续 (之后允许写回新文件)，
    /// 留档失败就保持只读，绝不覆盖原件。
    fn after_corrupt_config(mut self, path: &Path) -> Self {
        match preserve_corrupt_config(path) {
            Some(backup) => self.load_warnings.push(format!(
                "配置文件损坏，已留档为 {}；本次使用默认配置",
                backup.display()
            )),
            None => {
                self.read_only = true;
                self.load_warnings
                    .push("配置文件损坏且留档失败；本次使用默认配置，且不会写回原文件".to_string());
            }
        }
        self
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(FILE_NAME)
    }

    /// 下载到的文件放哪里：用户指定优先，否则 `%USERPROFILE%\Downloads\video-toolbox`。
    pub fn downloads_dir(&self) -> PathBuf {
        self.downloads_dir
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| default_downloads_dir(&self.dir))
    }

    /// 转换输出的默认目录：用户指定优先，否则与下载保存目录的默认值一致。
    pub fn convert_dir(&self) -> PathBuf {
        self.convert_dir
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| default_downloads_dir(&self.dir))
    }

    /// 下载记录的持久化文件。
    pub fn downloads_index(&self) -> PathBuf {
        self.dir.join("downloads.json")
    }

    /// yt-dlp 与 ffmpeg 的托管目录：缺哪个由 yt-dlp crate 自己下载。
    pub fn bin_dir(&self) -> PathBuf {
        self.dir.join("bin")
    }

    /// 写回磁盘：先写同目录的临时文件，再原子替换。
    ///
    /// 失败把原因交回调用方：配置写不进去时界面要提示一次，不能只进日志。
    pub fn save(&self) -> Result<(), String> {
        if self.read_only {
            return Err(
                "配置为只读 (版本高于本程序或原文件无法读取)，未写回 config.json".to_string(),
            );
        }
        let file = ConfigFile {
            version: CONFIG_VERSION,
            ffmpeg: self.ffmpeg.clone(),
            ffprobe: self.ffprobe.clone(),
            mediainfo: self.mediainfo.clone(),
            whisper_server: self.whisper_server.clone(),
            ytdlp: self.ytdlp.clone(),
            node: self.node.clone(),
            downloads_dir: self.downloads_dir.clone(),
            convert_dir: self.convert_dir.clone(),
            whisper: self.whisper.clone(),
            ai: self.ai.clone(),
        };
        let text = serde_json::to_string_pretty(&file)
            .map_err(|error| format!("配置序列化失败：{error}"))?;
        std::fs::create_dir_all(&self.dir)
            .map_err(|error| format!("无法创建配置目录 {}：{error}", self.dir.display()))?;
        // 临时文件与目标同目录，`rename` 才是同卷的原子替换。
        let path = self.path();
        let temp = path.with_extension("json.tmp");
        // 写完先 `sync_all` 再 rename：掉电时不能留下 0 字节的 config.json。
        if let Err(error) = write_and_sync(&temp, &text) {
            let _ = std::fs::remove_file(&temp);
            return Err(format!("写入 {} 失败：{error}", temp.display()));
        }
        if let Err(error) = std::fs::rename(&temp, &path) {
            let _ = std::fs::remove_file(&temp);
            return Err(format!("替换 {} 失败：{error}", path.display()));
        }
        Ok(())
    }

    fn apply(&mut self, file: ConfigFile) {
        self.ffmpeg = file.ffmpeg;
        self.ffprobe = file.ffprobe;
        self.mediainfo = file.mediainfo;
        self.whisper_server = file.whisper_server;
        self.ytdlp = file.ytdlp;
        self.node = file.node;
        self.downloads_dir = file.downloads_dir;
        self.convert_dir = file.convert_dir;
        self.whisper = file.whisper;
        self.ai = file.ai;
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            dir: default_dir(),
            load_warnings: Vec::new(),
            read_only: false,
            ffmpeg: None,
            ffprobe: None,
            mediainfo: None,
            whisper_server: None,
            ytdlp: None,
            node: None,
            downloads_dir: None,
            convert_dir: None,
            whisper: WhisperConfig::default(),
            ai: AiConfig::default(),
        }
    }
}

/// 落盘形状与 [`Config`] 分开：`dir` 不进文件。
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct ConfigFile {
    /// 老文件没有这一项，按当前版本读；新文件写入 [`CONFIG_VERSION`]。
    #[serde(default = "current_config_version")]
    version: u32,
    ffmpeg: Option<String>,
    ffprobe: Option<String>,
    mediainfo: Option<String>,
    whisper_server: Option<String>,
    ytdlp: Option<String>,
    node: Option<String>,
    downloads_dir: Option<String>,
    convert_dir: Option<String>,
    whisper: WhisperConfig,
    ai: AiConfig,
}

fn current_config_version() -> u32 {
    CONFIG_VERSION
}

impl ConfigFile {
    /// 读入前的版本处理：更高版本只提示，低版本按当前版本补齐。
    fn prepare(mut file: Self) -> Self {
        file.migrate();
        file
    }

    /// 迁移点：以后加字段时按 `file.version` 逐级升级，再统一写回当前版本。
    fn migrate(&mut self) {
        if self.version == 0 {
            self.version = 1;
        }
        // v1 → v2：把仍然是旧默认值的提示词换成新默认值；视觉校验字段在 v2 里是布尔值。
        if self.version <= CONFIG_VERSION
            && LEGACY_DEFAULT_PROMPTS
                .iter()
                .any(|legacy| self.ai.prompt.trim() == *legacy)
        {
            self.ai.prompt = DEFAULT_SUMMARY_PROMPT.to_string();
        }
        if self.version < 2 {
            self.version = 2;
        }
        // v2 → v3：视觉校验改为三模式；旧布尔值已在反序列化时映射为关闭 / 强制启用。
        if self.version < 3 {
            self.version = 3;
        }
        self.version = self.version.max(CONFIG_VERSION);
    }

    /// 整份反序列化失败时逐字段抢救：坏的字段退回默认值，好的照常读出来。
    fn salvage(text: &str) -> Self {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return Self::default();
        };
        let version = value
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .and_then(|version| u32::try_from(version).ok())
            .unwrap_or(CONFIG_VERSION);
        let mut file = Self {
            version,
            ..Default::default()
        };
        if let Ok(Some(text)) = serde_json::from_value::<Option<String>>(value_of(&value, "ffmpeg"))
        {
            file.ffmpeg = normalize_optional(text);
        }
        if let Ok(Some(text)) =
            serde_json::from_value::<Option<String>>(value_of(&value, "ffprobe"))
        {
            file.ffprobe = normalize_optional(text);
        }
        if let Ok(Some(text)) =
            serde_json::from_value::<Option<String>>(value_of(&value, "mediainfo"))
        {
            file.mediainfo = normalize_optional(text);
        }
        if let Ok(Some(text)) =
            serde_json::from_value::<Option<String>>(value_of(&value, "whisper_server"))
        {
            file.whisper_server = normalize_optional(text);
        }
        if let Ok(Some(text)) = serde_json::from_value::<Option<String>>(value_of(&value, "ytdlp"))
        {
            file.ytdlp = normalize_optional(text);
        }
        if let Ok(Some(text)) = serde_json::from_value::<Option<String>>(value_of(&value, "node")) {
            file.node = normalize_optional(text);
        }
        if let Ok(Some(text)) =
            serde_json::from_value::<Option<String>>(value_of(&value, "downloads_dir"))
        {
            file.downloads_dir = normalize_optional(text);
        }
        if let Ok(Some(text)) =
            serde_json::from_value::<Option<String>>(value_of(&value, "convert_dir"))
        {
            file.convert_dir = normalize_optional(text);
        }
        if let Ok(whisper) = serde_json::from_value(value_of(&value, "whisper")) {
            file.whisper = whisper;
        }
        if let Ok(ai) = serde_json::from_value(value_of(&value, "ai")) {
            file.ai = ai;
        }
        file
    }
}

/// 把损坏的配置改名留档；返回留档路径，改名失败时返回 `None`。
///
/// 与下载记录同一套做法：留档成功才允许后续按默认值写回新文件，失败就保持只读。
fn preserve_corrupt_config(path: &Path) -> Option<PathBuf> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S%.3f");
    for attempt in 0..100 {
        let name = if attempt == 0 {
            format!("config.json.bak-{stamp}")
        } else {
            format!("config.json.bak-{stamp}-{attempt}")
        };
        let backup = path.with_file_name(name);
        if backup.exists() {
            continue;
        }
        match std::fs::rename(path, &backup) {
            Ok(()) => return Some(backup),
            Err(error) => {
                crate::logger::error(format!("配置留档到 {} 失败：{error}", backup.display()));
                return None;
            }
        }
    }
    None
}

/// 写临时文件并刷盘；只有 `sync_all` 成功才算写完。
fn write_and_sync(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::File::create(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

fn value_of(value: &serde_json::Value, key: &str) -> serde_json::Value {
    value.get(key).cloned().unwrap_or(serde_json::Value::Null)
}

/// 空串与纯空白一律当「没填」，落回自动检测。
fn normalize_optional(text: String) -> Option<String> {
    let text = text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// 解析 `--config-dir <目录>` 与 `--config-dir=<目录>` 两种写法。
pub fn config_dir_from_args(mut args: impl Iterator<Item = String>) -> Option<PathBuf> {
    let inline_prefix = format!("{CONFIG_DIR_ARG}=");
    while let Some(arg) = args.next() {
        if arg == CONFIG_DIR_ARG {
            if let Some(value) = args.next() {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(PathBuf::from(value));
                }
            }
        } else if let Some(value) = arg.strip_prefix(&inline_prefix) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(PathBuf::from(value));
            }
        }
    }
    None
}

/// `%APPDATA%\video-toolbox`；没有 APPDATA 时退到当前目录下的隐藏文件夹。
fn default_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(|base| PathBuf::from(base).join("video-toolbox"))
        .unwrap_or_else(|| PathBuf::from(".video-toolbox"))
}

/// `%USERPROFILE%\Downloads\video-toolbox`；取不到用户目录时退到配置目录下的 downloads。
fn default_downloads_dir(config_dir: &Path) -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(|base| PathBuf::from(base).join("Downloads").join("video-toolbox"))
        .unwrap_or_else(|| config_dir.join("downloads"))
}

#[cfg(test)]
mod tests {
    use super::{
        AiConfig, Config, ConfigFile, VisualCheckMode, WhisperConfig, config_dir_from_args,
    };
    use std::path::PathBuf;

    fn parse(args: &[&str]) -> Option<PathBuf> {
        config_dir_from_args(args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn reads_the_config_dir_argument_in_both_spellings() {
        assert_eq!(
            parse(&["--config-dir", "D:\\tmp"]),
            Some(PathBuf::from("D:\\tmp"))
        );
        assert_eq!(
            parse(&["--config-dir=D:\\tmp"]),
            Some(PathBuf::from("D:\\tmp"))
        );
        assert_eq!(
            parse(&["--other", "--config-dir", "D:\\tmp", "--last"]),
            Some(PathBuf::from("D:\\tmp"))
        );
    }

    #[test]
    fn ignores_a_missing_or_empty_config_dir() {
        assert_eq!(parse(&["--config-dir"]), None);
        assert_eq!(parse(&["--config-dir", "  "]), None);
        assert_eq!(parse(&["--config-dir="]), None);
        assert_eq!(parse(&[]), None);
    }

    #[test]
    fn chat_endpoint_appends_the_path_only_once() {
        let base = |url: &str| AiConfig {
            base_url: url.to_string(),
            ..Default::default()
        };
        assert_eq!(
            base("https://api.deepseek.com").chat_endpoint(),
            "https://api.deepseek.com/chat/completions"
        );
        assert_eq!(
            base("https://api.deepseek.com/").chat_endpoint(),
            "https://api.deepseek.com/chat/completions"
        );
        assert_eq!(
            base("https://api.openai.com/v1/chat/completions").chat_endpoint(),
            "https://api.openai.com/v1/chat/completions"
        );
    }

    #[test]
    fn a_broken_field_does_not_reset_the_whole_config() {
        let text = r#"{
            "ffprobe": "C:\\tools\\ffprobe.exe",
            "whisper_server": "C:\\tools\\Whisper-Server.exe",
            "whisper": {"model": "medium", "language": "zh", "device": "cuda", "port": 9000},
            "ai": "not an object"
        }"#;
        let file = ConfigFile::salvage(text);
        assert_eq!(file.ffprobe.as_deref(), Some("C:\\tools\\ffprobe.exe"));
        assert_eq!(
            file.whisper_server.as_deref(),
            Some("C:\\tools\\Whisper-Server.exe")
        );
        assert_eq!(file.whisper.model, "medium");
        assert_eq!(file.whisper.port, 9000);
        // 坏掉的 ai 退回默认值，其它字段不受影响。
        assert_eq!(file.ai.model, AiConfig::default().model);
    }

    #[test]
    fn missing_fields_fall_back_to_defaults() {
        let config: ConfigFile = serde_json::from_str("{}").unwrap();
        assert_eq!(config.version, 3, "老文件没有 version，按当前版本读");
        assert!(config.ffprobe.is_none());
        assert_eq!(config.whisper.model, WhisperConfig::default().model);
        assert_eq!(config.whisper.port, 8000);
        assert_eq!(
            config.ai.visual_check,
            VisualCheckMode::Off,
            "视觉校验默认关闭"
        );
        assert_eq!(config.ai.prompt, super::DEFAULT_SUMMARY_PROMPT);
    }

    #[test]
    fn downloads_dir_follows_the_configured_value() {
        let mut config = Config {
            downloads_dir: Some("D:\\videos".to_string()),
            ..Default::default()
        };
        assert_eq!(config.downloads_dir(), PathBuf::from("D:\\videos"));
        config.downloads_dir = Some("   ".to_string());
        assert!(config.downloads_dir().ends_with("Downloads\\video-toolbox"));
    }

    #[test]
    fn convert_dir_defaults_to_the_same_place_as_downloads() {
        let mut config = Config::default();
        assert_eq!(config.convert_dir(), config.downloads_dir());
        config.convert_dir = Some("E:\\renders".to_string());
        assert_eq!(config.convert_dir(), PathBuf::from("E:\\renders"));
        config.convert_dir = Some("   ".to_string());
        assert_eq!(config.convert_dir(), config.downloads_dir());
    }

    #[test]
    fn old_config_without_version_salvages_as_current() {
        let file = ConfigFile::salvage(r#"{"ffprobe": "/tools/ffprobe"}"#);
        assert_eq!(file.version, 3);
        assert_eq!(file.ffprobe.as_deref(), Some("/tools/ffprobe"));
    }

    #[test]
    fn legacy_default_prompt_is_upgraded_but_custom_prompt_is_kept() {
        let legacy = super::LEGACY_DEFAULT_PROMPTS[1];
        let config: ConfigFile = serde_json::from_str(&format!(
            r#"{{"version":1,"ai":{{"prompt":{}}}}}"#,
            serde_json::to_string(legacy).unwrap()
        ))
        .unwrap();
        let migrated = ConfigFile::prepare(config);
        assert_eq!(migrated.version, 3);
        assert_eq!(migrated.ai.prompt, super::DEFAULT_SUMMARY_PROMPT);
        assert_eq!(migrated.ai.visual_check, VisualCheckMode::Off);

        let custom: ConfigFile = serde_json::from_str(
            r#"{"version":1,"ai":{"prompt":"我自己的提示词","visual_check":true}}"#,
        )
        .unwrap();
        let migrated = ConfigFile::prepare(custom);
        assert_eq!(migrated.ai.prompt, "我自己的提示词");
        assert_eq!(migrated.ai.visual_check, VisualCheckMode::Force);
    }

    #[test]
    fn visual_check_mode_migrates_old_bools_and_round_trips_labels() {
        let old_true: ConfigFile =
            serde_json::from_str(r#"{"version":2,"ai":{"visual_check":true}}"#).unwrap();
        assert_eq!(old_true.ai.visual_check, VisualCheckMode::Force);
        let old_false: ConfigFile =
            serde_json::from_str(r#"{"version":2,"ai":{"visual_check":false}}"#).unwrap();
        assert_eq!(old_false.ai.visual_check, VisualCheckMode::Off);

        for (text, expected) in [
            ("off", VisualCheckMode::Off),
            ("full_download", VisualCheckMode::FullDownload),
            ("force", VisualCheckMode::Force),
        ] {
            let config: ConfigFile =
                serde_json::from_str(&format!(r#"{{"ai":{{"visual_check":"{text}"}}}}"#)).unwrap();
            assert_eq!(config.ai.visual_check, expected);
            assert_eq!(VisualCheckMode::from_index(expected.index()), expected);
        }
        let saved = serde_json::to_string(&AiConfig {
            visual_check: VisualCheckMode::FullDownload,
            ..Default::default()
        })
        .unwrap();
        assert!(
            saved.contains("\"visual_check\":\"full_download\""),
            "{saved}"
        );
        assert!(!VisualCheckMode::Off.enabled(true));
        assert!(VisualCheckMode::FullDownload.enabled(true));
        assert!(!VisualCheckMode::FullDownload.enabled(false));
        assert!(VisualCheckMode::Force.enabled(false));
    }

    #[test]
    fn a_newer_config_version_is_reported_after_load() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-config-version-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            r#"{"version": 99, "ffmpeg": "/tools/ffmpeg"}"#,
        )
        .unwrap();
        let config = Config::load_from(dir.clone());
        assert_eq!(config.ffmpeg.as_deref(), Some("/tools/ffmpeg"));
        assert!(
            config
                .load_warnings
                .iter()
                .any(|warning| warning.contains("99")),
            "读到更高版本时要留下提示：{:?}",
            config.load_warnings
        );

        // 只读：改一项设置也写不回去，原文件与版本号都必须原样。
        assert!(config.read_only, "更高版本的配置必须只读");
        let mut config = config;
        config.ai.model = "changed".to_string();
        assert!(config.save().is_err(), "只读配置不能写回");
        let text = std::fs::read_to_string(dir.join("config.json")).unwrap();
        assert!(text.contains("\"version\": 99"), "版本号不能被降级：{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_values_fall_back_to_defaults_with_warnings() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-config-invalid-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            r#"{"whisper":{"port":0},"ai":{"base_url":"api.example.com/v1","temperature":9.0}}"#,
        )
        .unwrap();

        let config = Config::load_from(dir.clone());
        assert_eq!(config.whisper.port, 8000, "端口 0 要退回默认值");
        assert_eq!(
            config.ai.base_url,
            AiConfig::default().base_url,
            "没有 scheme 的地址要退回默认值"
        );
        assert_eq!(
            config.ai.temperature,
            AiConfig::default().temperature,
            "越界的 temperature 要退回默认值"
        );

        let warnings = config.load_warnings;
        assert!(
            warnings.iter().any(|warning| warning.contains("端口")),
            "{warnings:?}"
        );
        assert!(
            warnings.iter().any(|warning| warning.contains("http(s)")),
            "{warnings:?}"
        );
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("temperature")),
            "{warnings:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_truncated_config_is_backed_up_and_not_overwritten() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-config-corrupt-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("config.json"),
            "{\"ffmpeg\": \"C:\\tools\\ffmpeg.exe\", \"whisper\": {",
        )
        .unwrap();

        let mut config = Config::load_from(dir.clone());
        assert!(
            config
                .load_warnings
                .iter()
                .any(|warning| warning.contains("损坏")),
            "损坏时必须留下提示：{:?}",
            config.load_warnings
        );
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.starts_with("config.json.bak-"))
            .collect();
        assert_eq!(backups.len(), 1, "坏文件应当留档一次：{backups:?}");
        assert!(
            !dir.join("config.json").exists(),
            "损坏的原件不该继续占着原路径"
        );

        // 留档成功后才允许写回一份新的默认配置。
        config.ai.model = "after-backup".to_string();
        config.save().expect("留档后应当可以写回");
        let text = std::fs::read_to_string(dir.join("config.json")).unwrap();
        assert!(text.contains("after-backup"));
        assert!(text.contains("\"version\": 3"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_valid_json_that_is_not_an_object_is_treated_as_corrupt() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-config-array-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.json"), "[]").unwrap();

        let config = Config::load_from(dir.clone());
        assert!(
            config
                .load_warnings
                .iter()
                .any(|warning| warning.contains("损坏")),
            "不是对象的配置同样要提示：{:?}",
            config.load_warnings
        );
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.starts_with("config.json.bak-"))
            .collect();
        assert_eq!(backups.len(), 1, "坏文件应当留档：{backups:?}");
        assert!(!dir.join("config.json").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_config_stays_read_only() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-config-unreadable-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // 用一个同名目录让 read_to_string 失败：不是「文件不存在」，不能静默重置。
        std::fs::create_dir_all(dir.join("config.json")).unwrap();

        let config = Config::load_from(dir.clone());
        assert!(
            config
                .load_warnings
                .iter()
                .any(|warning| warning.contains("读取配置")),
            "读不到配置时要留下提示：{:?}",
            config.load_warnings
        );
        assert!(config.read_only, "读不到原件时必须保持只读");
        assert!(config.save().is_err(), "读不到原件时不能拿默认值覆盖它");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_is_written_atomically_and_reports_failures() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-config-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let mut config = Config {
            dir: dir.clone(),
            ..Default::default()
        };
        config.ai.model = "test-model".to_string();
        config.save().expect("正常目录应当能写");

        let text = std::fs::read_to_string(config.path()).unwrap();
        assert!(text.contains("test-model"));
        assert!(text.contains("\"version\": 3"), "新配置要带 schema 版本");
        assert!(!dir.join("config.json.tmp").exists(), "临时文件不能残留");

        // 第二次写盘要在已有文件上原子替换，Windows 上同样不能失败。
        config.ai.model = "second-model".to_string();
        config.save().expect("覆盖已有配置应当成功");
        let text = std::fs::read_to_string(config.path()).unwrap();
        assert!(text.contains("second-model"));

        // 把配置目录换成一个普通文件：创建目录失败，调用方必须拿到错误。
        let blocked = dir.join("blocked");
        std::fs::write(&blocked, b"x").unwrap();
        let broken = Config {
            dir: blocked,
            ..Default::default()
        };
        assert!(broken.save().is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
