//! 视觉校验所需的视频帧：探测时长、按时间点抽帧与临时目录清理。
//!
//! 抽帧复用 `probe` 里的外部进程封装：带超时、带 `CREATE_NO_WINDOW`，不会在窗口
//! 子系统下弹出黑窗口。

use crate::probe::{self, RunOutcome};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 单帧抽取的预算；正常视频都是秒级完成。
const FRAME_TIMEOUT: Duration = Duration::from_secs(60);

/// 用 ffprobe 读视频时长 (秒)；ffprobe 缺失或读不出来时返回 `None`。
pub fn video_duration(ffprobe: Option<&Path>, video: &Path) -> Option<f64> {
    let ffprobe = ffprobe.filter(|path| path.is_file())?;
    let args = [
        "-v",
        "error",
        "-show_entries",
        "format=duration",
        "-of",
        "default=noprint_wrappers=1:nokey=1",
    ];
    let output = probe::run(ffprobe, &args, video).ok()?;
    let text = String::from_utf8_lossy(&output);
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
}

/// 在 `timestamp` 秒处抽一帧，缩到 `width` 宽并以 JPEG 写到 `out`。
///
/// `Ok(true)` 表示抽到了画面；`Ok(false)` 表示该时刻没有可解码画面 (例如超出时长)，
/// 调用方会把这件事告诉模型；启动失败、超时仍然返回 `Err`。
pub fn extract_frame(
    ffmpeg: &Path,
    video: &Path,
    timestamp: f64,
    width: u32,
    out: &Path,
) -> Result<bool, String> {
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("无法创建帧目录 {}：{error}", parent.display()))?;
    }
    let _ = std::fs::remove_file(out);
    let timestamp = if timestamp.is_finite() {
        timestamp.max(0.0)
    } else {
        0.0
    };
    let args = vec![
        "-y".to_string(),
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-ss".to_string(),
        format!("{timestamp:.3}"),
        "-i".to_string(),
        video.display().to_string(),
        "-frames:v".to_string(),
        "1".to_string(),
        "-vf".to_string(),
        format!("scale={width}:-2:force_original_aspect_ratio=decrease"),
        "-q:v".to_string(),
        "4".to_string(),
        out.display().to_string(),
    ];
    match probe::run_cancellable(ffmpeg, &args, None, FRAME_TIMEOUT, "截取视频帧", &|| false) {
        Ok(RunOutcome::Done(_)) => Ok(out.is_file()
            && std::fs::metadata(out)
                .map(|meta| meta.len() > 0)
                .unwrap_or(false)),
        Ok(RunOutcome::Cancelled) => Err("截取视频帧被取消".to_string()),
        Err(error) => {
            // 超出视频末尾时 ffmpeg 会以非 0 退出且不产出文件；这属于「这一时刻没有画面」。
            // 进程起不来、超时或等待失败才是真正的错误。
            if error.starts_with("无法启动") || error.contains("超时") || error.starts_with("等待")
            {
                Err(error)
            } else {
                Ok(false)
            }
        }
    }
}

/// 一次视觉校验使用的临时帧目录；离开作用域自动删掉。
pub struct TempFrameDir {
    path: PathBuf,
}

impl TempFrameDir {
    pub fn new() -> Result<Self, String> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "video-toolbox-frames-{}-{stamp}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path)
            .map_err(|error| format!("无法创建临时帧目录 {}：{error}", path.display()))?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFrameDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
