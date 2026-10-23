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
    /// yt-dlp 解 YouTube 签名时用的 JS 运行时；解析出来的路径会随 `--js-runtimes` 交给它。
    Node,
}

impl Tool {
    pub fn label(self) -> &'static str {
        match self {
            Tool::Ffmpeg => "FFmpeg",
            Tool::Ffprobe => "FFprobe",
            Tool::Mediainfo => "MediaInfo",
            Tool::Whisper => "Whisper-Server",
            Tool::Ytdlp => "yt-dlp",
            Tool::Node => "Node.js",
        }
    }

    pub fn exe(self) -> &'static str {
        match self {
            Tool::Ffmpeg => "ffmpeg",
            Tool::Ffprobe => "ffprobe",
            Tool::Mediainfo => "mediainfo",
            Tool::Whisper => "Whisper-Server",
            Tool::Ytdlp => "yt-dlp",
            Tool::Node => "node",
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
            Tool::Node => &["NODE", "NODE_HOME"],
        }
    }

    pub fn placeholder(self) -> &'static str {
        match self {
            Tool::Ffmpeg => "未检测到 FFmpeg，下载时会自动获取",
            Tool::Ffprobe => "未检测到 FFprobe",
            Tool::Mediainfo => "未检测到 MediaInfo",
            Tool::Whisper => "未检测到 Whisper-Server",
            Tool::Ytdlp => "未检测到 yt-dlp，下载时会自动获取",
            Tool::Node => "未检测到 Node.js，YouTube 的部分格式将取不到",
        }
    }

    /// 固定槽位：界面上的工具数组与防抖代数按它对齐。
    pub fn index(self) -> usize {
        match self {
            Tool::Ffmpeg => 0,
            Tool::Ffprobe => 1,
            Tool::Mediainfo => 2,
            Tool::Whisper => 3,
            Tool::Ytdlp => 4,
            Tool::Node => 5,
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

/// 自动检测：先看专用环境变量，再按 PATH 搜索。检测结果顺手记进日志。
pub fn detect(tool: Tool) -> Option<PathBuf> {
    let found = detect_quietly(tool);
    // 工具链问题的第一现场：日志里留一行「谁检测到了什么」。
    crate::logger::info(format!(
        "检测 {}：{}",
        tool.label(),
        found
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "未找到".to_string())
    ));
    found
}

fn detect_quietly(tool: Tool) -> Option<PathBuf> {
    for name in tool.env_vars() {
        if let Some(raw) = std::env::var_os(name)
            && let Some(path) = resolve_env_candidate(tool, &raw)
        {
            return Some(path);
        }
    }
    which(tool.exe())
}

/// 解析用户手动填写的一行：可执行文件、工具所在目录，或 PATH 里的命令名。
///
/// 与环境变量的口径保持一致：填目录时在目录里找该工具的可执行文件，而不是直接
/// 当作「没填对」。
pub fn resolve_user_path(tool: Tool, text: &str) -> Option<PathBuf> {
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
    use super::{Tool, is_video_path, resolve_user_path};
    use std::path::Path;

    #[test]
    fn tool_indices_are_unique() {
        let tools = [
            Tool::Ffmpeg,
            Tool::Ffprobe,
            Tool::Mediainfo,
            Tool::Whisper,
            Tool::Ytdlp,
            Tool::Node,
        ];
        let mut indices: Vec<usize> = tools.iter().map(|tool| tool.index()).collect();
        indices.sort_unstable();
        assert_eq!(indices, vec![0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn only_video_extensions_are_accepted() {
        assert!(is_video_path(Path::new("C:\\videos\\a.MKV")));
        assert!(is_video_path(Path::new("a.mp4")));
        assert!(!is_video_path(Path::new("a.txt")));
        assert!(!is_video_path(Path::new("no_extension")));
    }

    #[test]
    fn empty_or_missing_manual_paths_are_ignored() {
        assert!(resolve_user_path(Tool::Ffprobe, "").is_none());
        assert!(resolve_user_path(Tool::Ffprobe, "   ").is_none());
        assert!(resolve_user_path(Tool::Ffprobe, "C:\\definitely\\missing\\ffprobe.exe").is_none());
    }

    #[test]
    fn a_manual_directory_is_searched_for_the_tool_executable() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-tool-dir-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let name = super::exe_candidates(Tool::Ffprobe.exe())[0].clone();
        std::fs::write(dir.join(&name), b"").unwrap();

        assert_eq!(
            resolve_user_path(Tool::Ffprobe, dir.to_str().unwrap()),
            Some(dir.join(&name)),
            "填目录时应在目录里找到可执行文件"
        );
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(
            resolve_user_path(Tool::Ffprobe, empty.to_str().unwrap()).is_none(),
            "目录里没有对应工具时不能乱指"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
