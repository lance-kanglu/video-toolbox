//! 外部工具定位：专用环境变量优先，其次 PATH 搜索。
//!
//! 环境变量可以给可执行文件本身，也可以给它所在的文件夹；两条路都取不到就返回 None，
//! 由界面提示手动指定。

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// 下载合流与音频处理都要用；yt-dlp 缺它时会自己下载。
    Ffmpeg,
    Ffprobe,
    Mediainfo,
    /// 本地语音转文字服务 (Whisper-Server)。
    Whisper,
    /// 下载元数据与抓流；yt-dlp crate 缺它时会自己下载。
    Ytdlp,
    /// yt-dlp 解 YouTube 签名时用的 JS 运行时；只跟随环境变量与 PATH，不给「浏览」。
    Deno,
}

impl Tool {
    pub fn label(self) -> &'static str {
        match self {
            Tool::Ffmpeg => "FFmpeg",
            Tool::Ffprobe => "FFprobe",
            Tool::Mediainfo => "MediaInfo",
            Tool::Whisper => "Whisper-Server",
            Tool::Ytdlp => "yt-dlp",
            Tool::Deno => "Deno",
        }
    }

    pub fn exe(self) -> &'static str {
        match self {
            Tool::Ffmpeg => "ffmpeg",
            Tool::Ffprobe => "ffprobe",
            Tool::Mediainfo => "mediainfo",
            Tool::Whisper => "Whisper-Server",
            Tool::Ytdlp => "yt-dlp",
            Tool::Deno => "deno",
        }
    }

    /// 优先读取的专用环境变量。
    pub fn env_vars(self) -> &'static [&'static str] {
        match self {
            Tool::Ffmpeg => &["FFMPEG", "FFMPEG_PATH"],
            Tool::Ffprobe => &["FFPROBE", "FFPROBE_PATH"],
            Tool::Mediainfo => &["MEDIAINFO", "MEDIAINFO_PATH"],
            Tool::Whisper => &["WHISPER_SERVER", "WHISPER_SERVER_PATH"],
            Tool::Ytdlp => &["YT_DLP", "YT_DLP_PATH", "YTDLP"],
            Tool::Deno => &["DENO", "DENO_PATH"],
        }
    }

    pub fn placeholder(self) -> &'static str {
        match self {
            Tool::Ffmpeg => "未检测到 FFmpeg，下载时会自动获取",
            Tool::Ffprobe => "未检测到 FFprobe，请点击「自动」或「浏览」",
            Tool::Mediainfo => "未检测到 MediaInfo，请点击「自动」或「浏览」",
            Tool::Whisper => "未检测到 Whisper-Server，请点击「自动」或「浏览」",
            Tool::Ytdlp => "未检测到 yt-dlp，下载时会自动获取",
            Tool::Deno => "未检测到 Deno，下载的 YouTube 功能将不完整",
        }
    }

    /// 是否允许用「浏览」手动指定可执行文件。
    ///
    /// Deno 只跟随环境变量与 PATH，其余工具都可以手动挑一份。
    pub fn browsable(self) -> bool {
        !matches!(self, Tool::Deno)
    }

    /// 自动检测失败时，接在「未找到 <名字>，」后面的一句提示。
    pub fn missing_hint(self) -> &'static str {
        if matches!(self, Tool::Deno) {
            "YouTube 的部分格式可能取不到"
        } else {
            "请点击「浏览」手动指定"
        }
    }
}

/// 配置目录 `bin` 下由程序托管的可执行文件路径 (下载回来的那份)。
pub fn bundled_path(bin_dir: &Path, tool: Tool) -> PathBuf {
    let name = exe_candidates(tool.exe())
        .into_iter()
        .next()
        .unwrap_or_else(|| tool.exe().to_string());
    bin_dir.join(name)
}

/// 自动检测：先看专用环境变量，再按 PATH 搜索。
pub fn detect(tool: Tool) -> Option<PathBuf> {
    for name in tool.env_vars() {
        if let Some(raw) = std::env::var_os(name)
            && let Some(path) = resolve_env_candidate(tool, &raw)
        {
            return Some(path);
        }
    }
    which(tool.exe())
}

/// 解析用户手动填写的一行。既接受绝对路径，也接受 PATH 里的命令名。
pub fn resolve_user_path(text: &str) -> Option<PathBuf> {
    let text = text.trim().trim_matches('"');
    if text.is_empty() {
        return None;
    }
    let path = PathBuf::from(text);
    if path.is_file() {
        return Some(path);
    }
    if path.is_dir() {
        return None;
    }
    which(text)
}

/// 在 PATH 里找可执行文件。
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for candidate in exe_candidates(name) {
            let full = dir.join(candidate);
            if full.is_file() {
                return Some(full);
            }
        }
    }
    None
}

fn resolve_env_candidate(tool: Tool, raw: &OsStr) -> Option<PathBuf> {
    let text = raw.to_string_lossy();
    let text = text.trim().trim_matches('"');
    if text.is_empty() {
        return None;
    }
    let path = PathBuf::from(text);
    if path.is_file() {
        return Some(path);
    }
    if path.is_dir() {
        for candidate in exe_candidates(tool.exe()) {
            let full = path.join(candidate);
            if full.is_file() {
                return Some(full);
            }
        }
        return None;
    }
    which(text)
}

fn exe_candidates(name: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        let with_ext = if name.to_ascii_lowercase().ends_with(".exe") {
            name.to_string()
        } else {
            format!("{name}.exe")
        };
        vec![with_ext, name.to_string()]
    }
    #[cfg(not(windows))]
    {
        vec![name.to_string()]
    }
}

/// 视频文件的判定只看扩展名：拖入几百个文件时不该为了判定去解析每一个。
pub fn is_video_path(path: &Path) -> bool {
    const VIDEO_EXTS: &[&str] = &[
        "mp4", "mkv", "mov", "avi", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "ts", "m2ts",
        "mts", "3gp", "3g2", "ogv", "vob", "asf", "rm", "rmvb", "f4v", "divx", "mxf", "y4m", "m2v",
        "m1v",
    ];
    path.extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .is_some_and(|ext| VIDEO_EXTS.contains(&ext.as_str()))
}

#[cfg(test)]
mod tests {
    use super::{is_video_path, resolve_user_path};
    use std::path::Path;

    #[test]
    fn only_video_extensions_are_accepted() {
        assert!(is_video_path(Path::new("C:\\videos\\a.MKV")));
        assert!(is_video_path(Path::new("a.mp4")));
        assert!(!is_video_path(Path::new("a.txt")));
        assert!(!is_video_path(Path::new("no_extension")));
    }

    #[test]
    fn empty_or_missing_manual_paths_are_ignored() {
        assert!(resolve_user_path("").is_none());
        assert!(resolve_user_path("   ").is_none());
        assert!(resolve_user_path("C:\\definitely\\missing\\ffprobe.exe").is_none());
    }
}
