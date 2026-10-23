//! 媒体信息分析：ffprobe 优先、mediainfo 兜底，归一化成界面与信息标签两套口径。
//!
//! 归一化与信息标签的写法照搬 Get-MediaInfo：
//! - 分辨率取高度加 `p`，编码取归一化名，色深加 `bit`，多条音轨用 ` + ` 连接；
//! - 信息标签形如 `1080p HEVC-10bit AAC`，没有视频轨时是 `N/A N/A AAC`。
//!
//! 桌面端表格比标签多要两列 (容器类型、分辨率与色深、采样率与码率)，所以这里多取
//! `format.format_name`、宽高与音频采样率 / 码率。

use serde_json::Value;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// 单个文件的分析预算：ffprobe / mediainfo 正常都在秒级，超时说明卡住了。
const PROBE_TIMEOUT: Duration = Duration::from_secs(120);
/// 轮询子进程状态的间隔。
const PROBE_POLL: Duration = Duration::from_millis(50);

/// 本次分析可用的外部工具。`None` 表示没有找到，调用方负责提示。
#[derive(Clone, Debug, Default)]
pub struct Tools {
    pub ffprobe: Option<PathBuf>,
    pub mediainfo: Option<PathBuf>,
}

/// 一行详情：界面直接显示这些字符串，信息标签也在这里算好。
#[derive(Clone, Debug)]
pub struct MediaEntry {
    /// 来源文件的完整路径：右键「打开目录」要用它定位。
    pub path: PathBuf,
    pub file_name: String,
    pub container: String,
    pub video_codec: String,
    pub resolution: String,
    pub audio_codec: String,
    pub audio_meta: String,
    pub tag: String,
}

#[derive(Default)]
struct MediaInfo {
    container: String,
    video: Option<VideoStream>,
    audio: Vec<AudioStream>,
}

struct VideoStream {
    codec: String,
    width: Option<u32>,
    height: Option<u32>,
    bit_depth: u32,
}

struct AudioStream {
    codec: String,
    sample_rate: Option<u32>,
    bit_rate: Option<u64>,
}

/// 分析一个文件。ffprobe 失败或缺失时回退 mediainfo；两边都不行才返回中文错误。
pub fn analyze(path: &Path, tools: &Tools) -> Result<MediaEntry, String> {
    if !path.is_file() {
        return Err("文件不存在".to_string());
    }

    let mut errors = Vec::new();
    if let Some(ffprobe) = &tools.ffprobe {
        match ffprobe_info(ffprobe, path) {
            Ok(mut info) => {
                enrich_from_mediainfo(&mut info, tools, path);
                return build_entry(path, info);
            }
            Err(message) => errors.push(format!("ffprobe: {message}")),
        }
    }
    if let Some(mediainfo) = &tools.mediainfo {
        match mediainfo_info(mediainfo, path) {
            Ok(info) => return build_entry(path, info),
            Err(message) => errors.push(format!("mediainfo: {message}")),
        }
    }

    if tools.ffprobe.is_none() && tools.mediainfo.is_none() {
        return Err(
            "未找到 ffprobe 或 mediainfo，请安装 FFmpeg / MediaInfo 并加入 PATH".to_string(),
        );
    }
    Err(errors.join("；"))
}

/// ffprobe 只读容器头，拿不到音频码率是常态 (MKV 里的 AAC 就是典型)：头里没这个字段。
/// 这时再用 mediainfo 补一次缺项，两条工具都不白跑 —— 界面要的是「采样率 + 码率」俱全。
fn enrich_from_mediainfo(info: &mut MediaInfo, tools: &Tools, path: &Path) {
    let missing = info
        .audio
        .iter()
        .any(|track| track.sample_rate.is_none() || track.bit_rate.is_none());
    if !missing {
        return;
    }
    let Some(mediainfo) = &tools.mediainfo else {
        return;
    };
    if let Ok(extra) = mediainfo_info(mediainfo, path) {
        merge_missing(info, extra);
    }
}

/// 只补缺项，不覆盖 ffprobe 给出的值：轨道顺序以 ffprobe 为准。
fn merge_missing(target: &mut MediaInfo, extra: MediaInfo) {
    if target.container.is_empty() {
        target.container = extra.container;
    }
    if target.video.is_none() {
        target.video = extra.video;
    }
    for (index, track) in target.audio.iter_mut().enumerate() {
        let Some(other) = extra.audio.get(index) else {
            continue;
        };
        if track.sample_rate.is_none() {
            track.sample_rate = other.sample_rate;
        }
        if track.bit_rate.is_none() {
            track.bit_rate = other.bit_rate;
        }
    }
}

fn ffprobe_info(exe: &Path, path: &Path) -> Result<MediaInfo, String> {
    let args = [
        "-v",
        "error",
        "-show_streams",
        "-show_format",
        "-of",
        "json",
    ];
    let output = run(exe, &args, path)?;
    let json = parse_json(&output)?;
    Ok(parse_ffprobe(&json, path))
}

fn mediainfo_info(exe: &Path, path: &Path) -> Result<MediaInfo, String> {
    let output = run(exe, &["--Output=JSON"], path)?;
    let json = parse_json(&output)?;
    Ok(parse_mediainfo(&json))
}

/// 运行外部命令。窗口子系统没有控制台，子进程若是控制台程序 (ffprobe / mediainfo)
/// 会自己弹一个黑窗口，所以必须带 `CREATE_NO_WINDOW`。
///
/// 失败时不能去掉这个标志重试：去掉之后子进程会拿到一个新控制台，黑窗口一闪而过，
/// 正是这里要避免的。启动不了就原样报回状态栏。
pub(crate) fn run(exe: &Path, args: &[&str], file: &Path) -> Result<Vec<u8>, String> {
    run_with_timeout(exe, args, Some(file), PROBE_TIMEOUT)
}

/// 一次带超时执行的结局：正常跑完，还是被调用方的取消开关中止。
pub(crate) enum RunOutcome {
    /// 正常退出，stdout 原样带回。
    Done(Vec<u8>),
    /// 等待期间取消开关被置位，子进程已被终止。
    Cancelled,
}

/// 执行外部命令，除超时外还可以按调用方的开关中止。
///
/// 字幕提取这类「可能卡在坏文件或网络盘上」的步骤复用它：超时与取消都走
/// 「kill + wait」同一条收尾路径，调用方拿到 [`RunOutcome::Cancelled`] 后按取消
/// 处理，而不是报成失败。
pub(crate) fn run_cancellable(
    exe: &Path,
    args: &[String],
    file: Option<&Path>,
    timeout: Duration,
    what: &str,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<RunOutcome, String> {
    run_process(exe, args, file, timeout, what, Some(cancelled))
}

/// 带超时与 `CREATE_NO_WINDOW` 的进程执行；`file` 为 `None` 时不再追加文件参数。
///
/// 单独拆出自定义超时版本，测试可以用几十毫秒验证「到点 kill 子进程」这条路，
/// 不必真的等 120 秒。
fn run_with_timeout(
    exe: &Path,
    args: &[&str],
    file: Option<&Path>,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    match run_process(exe, &args, file, timeout, "分析", None)? {
        RunOutcome::Done(stdout) => Ok(stdout),
        // 没有取消开关，进程内不会走到这一支。
        RunOutcome::Cancelled => Err("分析已取消".to_string()),
    }
}

fn run_process(
    exe: &Path,
    args: &[String],
    file: Option<&Path>,
    timeout: Duration,
    what: &str,
    cancelled: Option<&(dyn Fn() -> bool + Sync)>,
) -> Result<RunOutcome, String> {
    let mut command = Command::new(exe);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(file) = file {
        command.arg(file);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = command
        .spawn()
        .map_err(|error| format!("无法启动{what}进程 ({error})"))?;
    let stdout = child.stdout.take().map(read_all_thread);
    let stderr = child.stderr.take().map(read_all_thread);
    let deadline = Instant::now() + timeout;
    let status = loop {
        if cancelled.is_some_and(|is_cancelled| is_cancelled()) {
            let _ = child.kill();
            let _ = child.wait();
            // 与超时同一条路径：不能 join 读线程，孙进程可能还握着管道。
            drop(stdout);
            drop(stderr);
            return Ok(RunOutcome::Cancelled);
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                // 不能在这里 join 读线程：子进程若还有孙进程握着管道，join 会等到
                // 孙进程退出，超时就形同虚设。读线程靠管道关闭自行结束，这里丢掉句柄。
                drop(stdout);
                drop(stderr);
                return Err(format!("{what}超时 ({} 秒)", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(PROBE_POLL),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                drop(stdout);
                drop(stderr);
                return Err(format!("等待{what}进程失败 ({error})"));
            }
        }
    };
    Ok(RunOutcome::Done(finish(
        status,
        join(stdout),
        join(stderr),
    )?))
}

/// 在独立线程里把管道读空：只 `try_wait` 不读，子进程写满管道后会卡死。
fn read_all_thread(mut stream: impl Read + Send + 'static) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stream.read_to_end(&mut buffer);
        buffer
    })
}

fn join(handle: Option<std::thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
    handle
        .map(|handle| handle.join().unwrap_or_default())
        .unwrap_or_default()
}

fn finish(status: ExitStatus, stdout: Vec<u8>, stderr: Vec<u8>) -> Result<Vec<u8>, String> {
    if status.success() {
        return Ok(stdout);
    }
    let message = String::from_utf8_lossy(&stderr).trim().to_string();
    if message.is_empty() {
        Err(format!("退出码 {}", status.code().unwrap_or(-1)))
    } else {
        Err(message)
    }
}

fn parse_json(bytes: &[u8]) -> Result<Value, String> {
    // 部分 mediainfo 版本会带 UTF-8 BOM，serde_json 不认。
    let text = String::from_utf8_lossy(bytes);
    let text = text.trim_start_matches('\u{feff}').trim();
    serde_json::from_str(text).map_err(|error| format!("输出不是 JSON ({error})"))
}

fn parse_ffprobe(json: &Value, path: &Path) -> MediaInfo {
    let mut info = MediaInfo {
        container: container_from_ffprobe(
            json.pointer("/format/format_name")
                .and_then(Value::as_str)
                .unwrap_or(""),
            &extension(path),
        ),
        ..Default::default()
    };

    let Some(streams) = json.get("streams").and_then(Value::as_array) else {
        return info;
    };
    for stream in streams {
        match stream
            .get("codec_type")
            .and_then(Value::as_str)
            .unwrap_or("")
        {
            "video" if info.video.is_none() && !is_attached_pic(stream) => {
                let name = stream
                    .get("codec_name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let bit_depth = number(stream.get("bits_per_raw_sample"))
                    .filter(|bits| (8..=16).contains(bits))
                    .or_else(|| {
                        stream
                            .get("pix_fmt")
                            .and_then(Value::as_str)
                            .and_then(bit_depth_from_pix_fmt)
                    })
                    .unwrap_or(8);
                info.video = Some(VideoStream {
                    codec: video_codec(name),
                    width: number(stream.get("width")),
                    height: number(stream.get("height")),
                    bit_depth,
                });
            }
            "audio" => {
                let name = stream
                    .get("codec_name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let codec = audio_codec(name);
                // 多音轨只记一次同名编码，与 Get-MediaInfo 的口径一致。
                if !codec.is_empty() && !info.audio.iter().any(|track| track.codec == codec) {
                    info.audio.push(AudioStream {
                        codec,
                        sample_rate: number(stream.get("sample_rate")),
                        bit_rate: stream_bit_rate(stream),
                    });
                }
            }
            _ => {}
        }
    }
    info
}

fn parse_mediainfo(json: &Value) -> MediaInfo {
    let mut info = MediaInfo::default();
    let Some(tracks) = json.pointer("/media/track").and_then(Value::as_array) else {
        return info;
    };
    for track in tracks {
        match track.get("@type").and_then(Value::as_str).unwrap_or("") {
            "General" if info.container.is_empty() => {
                info.container = container_from_mediainfo(&text_field(track, "Format"));
            }
            "Video" if info.video.is_none() => {
                info.video = Some(VideoStream {
                    codec: video_codec_mediainfo(&text_field(track, "Format")),
                    width: number(track.get("Width")),
                    height: number(track.get("Height")),
                    bit_depth: number(track.get("BitDepth"))
                        .filter(|bits| (8..=16).contains(bits))
                        .unwrap_or(8),
                });
            }
            "Audio" => {
                let codec = audio_codec_mediainfo(&text_field(track, "Format"));
                if !codec.is_empty() && !info.audio.iter().any(|other| other.codec == codec) {
                    info.audio.push(AudioStream {
                        codec,
                        sample_rate: number(track.get("SamplingRate")),
                        bit_rate: number_u64(track.get("BitRate")),
                    });
                }
            }
            _ => {}
        }
    }
    info
}

fn build_entry(path: &Path, info: MediaInfo) -> Result<MediaEntry, String> {
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());

    let audio_codec = if info.audio.is_empty() {
        "N/A".to_string()
    } else {
        info.audio
            .iter()
            .map(|track| track.codec.as_str())
            .collect::<Vec<_>>()
            .join(" + ")
    };

    let (video_codec, resolution, tag) = match &info.video {
        Some(video) => {
            let height_label = video
                .height
                .map(|height| format!("{height}p"))
                .unwrap_or_else(|| "N/A".to_string());
            let resolution = match (video.width, video.height) {
                (Some(width), Some(height)) => {
                    format!("{width}×{height} {}bit", video.bit_depth)
                }
                (None, Some(height)) => format!("{height}p {}bit", video.bit_depth),
                _ => format!("N/A {}bit", video.bit_depth),
            };
            let tag = format!(
                "{height_label} {}-{}bit {audio_codec}",
                video.codec, video.bit_depth
            );
            (video.codec.clone(), resolution, tag)
        }
        None => {
            if info.audio.is_empty() {
                return Err("文件中没有视频或音频轨道".to_string());
            }
            (
                "N/A".to_string(),
                "—".to_string(),
                format!("N/A N/A {audio_codec}"),
            )
        }
    };

    let audio_meta = info
        .audio
        .first()
        .map(audio_meta)
        .unwrap_or_else(|| "—".to_string());

    Ok(MediaEntry {
        path: path.to_path_buf(),
        file_name,
        container: if info.container.is_empty() {
            "—".to_string()
        } else {
            info.container
        },
        video_codec,
        resolution,
        audio_codec,
        audio_meta,
        tag,
    })
}

/// 第一条音轨的采样率与码率；缺哪个就只写另一个，都没有写破折号。
fn audio_meta(track: &AudioStream) -> String {
    let rate = track.sample_rate.map(format_sample_rate);
    let bit_rate = track.bit_rate.filter(|bits| *bits > 0).map(format_bit_rate);
    match (rate, bit_rate) {
        (Some(rate), Some(bit_rate)) => format!("{rate} · {bit_rate}"),
        (Some(rate), None) => rate,
        (None, Some(bit_rate)) => bit_rate,
        (None, None) => "—".to_string(),
    }
}

fn format_sample_rate(rate: u32) -> String {
    let khz = rate as f64 / 1000.0;
    if (khz.fract()).abs() < f64::EPSILON {
        format!("{khz:.0} kHz")
    } else {
        let mut text = format!("{khz:.2}");
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
        format!("{text} kHz")
    }
}

fn format_bit_rate(bits: u64) -> String {
    format!("{} kb/s", (bits as f64 / 1000.0).round() as u64)
}

/// ffprobe 的 pix_fmt 取色深：`yuv420p10le` → 10，`yuv420p` → 8。
///
/// 不能只认第一个 `p` 后面的数字：`p010le` 这类写法要去掉 `le` / `be` 再解析。
fn bit_depth_from_pix_fmt(pix_fmt: &str) -> Option<u32> {
    let suffix = pix_fmt.rsplit_once('p')?.1;
    let digits = suffix
        .strip_suffix("le")
        .or_else(|| suffix.strip_suffix("be"))
        .unwrap_or(suffix);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value: u32 = digits.parse().ok()?;
    (8..=16).contains(&value).then_some(value)
}

fn is_attached_pic(stream: &Value) -> bool {
    stream
        .pointer("/disposition/attached_pic")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        == 1
}

/// 音频码率：先取 `bit_rate`，再退到 Matroska 的 `BPS` 标签。
///
/// mkvmerge 封装的文件会把每轨码率写进 `BPS` (ffmpeg 封装的不写)，而 Matroska 头里
/// 通常没有 `bit_rate` —— 少了这条，绝大多数 MKV 的码率一栏都只能空着。
fn stream_bit_rate(stream: &Value) -> Option<u64> {
    if let Some(bit_rate) = number_u64(stream.get("bit_rate")) {
        return Some(bit_rate);
    }
    let tag = stream.get("tags")?.get("BPS")?;
    let text = match tag {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    text.trim()
        .parse::<f64>()
        .ok()
        .map(|value| value.round() as u64)
}

/// 码率用 u64：4.29 Gbps 以上的素材用 u32 会解析失败或显示假值。
fn number_u64(value: Option<&Value>) -> Option<u64> {
    let value = value?;
    if let Some(number) = value.as_u64() {
        return Some(number);
    }
    let text = value.as_str()?.trim();
    text.parse::<f64>().ok().map(|number| number.round() as u64)
}

fn number(value: Option<&Value>) -> Option<u32> {
    let value = value?;
    if let Some(number) = value.as_u64() {
        return u32::try_from(number).ok();
    }
    let text = value.as_str()?.trim();
    text.parse::<f64>().ok().map(|number| number.round() as u32)
}

fn text_field(track: &Value, key: &str) -> String {
    track
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

fn extension(path: &Path) -> String {
    path.extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn container_from_ffprobe(format_name: &str, extension: &str) -> String {
    let primary = format_name.split(',').next().unwrap_or(format_name);
    match primary {
        "mov" | "mp4" | "m4a" | "3gp" | "3g2" | "mj2" => "MP4".to_string(),
        "matroska" => {
            if extension == "webm" {
                "WEBM".to_string()
            } else {
                "MKV".to_string()
            }
        }
        "webm" => "WEBM".to_string(),
        "avi" => "AVI".to_string(),
        "flv" => "FLV".to_string(),
        "mpegts" => "TS".to_string(),
        "mpeg" | "mpegvideo" => "MPEG".to_string(),
        "asf" => "ASF".to_string(),
        "ogg" => "OGG".to_string(),
        "wav" => "WAV".to_string(),
        "mp3" => "MP3".to_string(),
        "flac" => "FLAC".to_string(),
        "aac" => "AAC".to_string(),
        "rm" => "RM".to_string(),
        "" => String::new(),
        other => other.to_string(),
    }
}

fn container_from_mediainfo(format: &str) -> String {
    match format {
        "MPEG-4" => "MP4",
        "Matroska" => "MKV",
        "WebM" => "WEBM",
        "AVI" => "AVI",
        "Flash Video" => "FLV",
        "MPEG-TS" => "TS",
        "MPEG-PS" => "MPEG",
        "Windows Media" => "ASF",
        "Ogg" => "OGG",
        "Wave" => "WAV",
        "MPEG Audio" => "MP3",
        "FLAC" => "FLAC",
        "AAC" => "AAC",
        other => other,
    }
    .to_string()
}

fn video_codec(name: &str) -> String {
    match name {
        "h264" => "AVC",
        "hevc" | "h265" => "HEVC",
        "av1" => "AV1",
        "mpeg1video" | "mpeg2video" => "MPEG",
        "vc1" => "VC1",
        "vp8" => "VP8",
        "vp9" => "VP9",
        "" => "N/A",
        other => other,
    }
    .to_string()
}

fn video_codec_mediainfo(format: &str) -> String {
    match format {
        "AVC" => "AVC",
        "HEVC" => "HEVC",
        "AV1" => "AV1",
        "MPEG Video" => "MPEG",
        "VC-1" => "VC1",
        "VP8" => "VP8",
        "VP9" => "VP9",
        "" => "N/A",
        other => other,
    }
    .to_string()
}

fn audio_codec(name: &str) -> String {
    match name {
        "aac" => "AAC",
        "mp3" => "MP3",
        "dts" => "DTS",
        "flac" => "FLAC",
        "opus" => "OPUS",
        "vorbis" => "Vorbis",
        "ac3" => "AC3",
        "eac3" => "EAC3",
        "truehd" | "mlp" => "TrueHD",
        "pcm_s16le" | "pcm_s24le" | "pcm_s32le" | "pcm_f32le" | "pcm_u8" => "PCM",
        other => other,
    }
    .to_string()
}

fn audio_codec_mediainfo(format: &str) -> String {
    match format {
        "AAC LC" | "AAC" => "AAC",
        "MPEG Audio" => "MP3",
        "DTS" => "DTS",
        "FLAC" => "FLAC",
        "OPUS" => "OPUS",
        "Vorbis" => "Vorbis",
        "PCM" => "PCM",
        "AC-3" => "AC3",
        "E-AC-3" => "EAC3",
        "TrueHD" => "TrueHD",
        "MLP FBA" => "TrueHD",
        other => other,
    }
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::{
        AudioStream, MediaEntry, MediaInfo, RunOutcome, VideoStream, bit_depth_from_pix_fmt,
        build_entry, container_from_ffprobe, format_bit_rate, format_sample_rate, merge_missing,
        parse_ffprobe, run_cancellable, run_with_timeout,
    };
    use serde_json::json;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// 挂起的子进程必须在到点时被 kill，而不是陪它一起等。
    ///
    /// 用 `ping -n 30` 造一个固定跑几十秒的单进程，超时给 200 毫秒；测试只需要
    /// 验证「很快返回错误」与「错误带超时字样」，不必等满 120 秒。
    #[test]
    fn the_documented_probe_timeout_is_120_seconds() {
        assert_eq!(super::PROBE_TIMEOUT.as_secs(), 120);
    }

    #[test]
    #[cfg(windows)]
    fn a_hung_probe_is_killed_at_the_deadline() {
        let started = Instant::now();
        let error = run_with_timeout(
            Path::new("ping.exe"),
            &["-n", "30", "127.0.0.1"],
            None,
            Duration::from_millis(200),
        )
        .expect_err("挂起的进程应当超时");
        assert!(error.contains("超时"), "错误里应说明超时：{error}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "超时后应立即返回，实际耗时 {:?}",
            started.elapsed()
        );
    }

    /// 点中止时不能等超时：取消开关一置位就 kill 子进程并返回 `Cancelled`。
    #[test]
    #[cfg(windows)]
    fn a_cancelled_run_is_killed_before_the_deadline() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let setter = cancelled.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            setter.store(true, Ordering::SeqCst);
        });

        let started = Instant::now();
        let outcome = run_cancellable(
            Path::new("ping.exe"),
            &["-n".to_string(), "30".to_string(), "127.0.0.1".to_string()],
            None,
            Duration::from_secs(30),
            "分析",
            &|| cancelled.load(Ordering::SeqCst),
        )
        .expect("取消不是失败");
        assert!(matches!(outcome, RunOutcome::Cancelled));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "取消后应立即返回，实际耗时 {:?}",
            started.elapsed()
        );
    }

    /// 手动端到端检查：设置 `VIDEO_TOOLBOX_TEST_MEDIA` 指向一个真实视频，再运行
    /// `cargo test -- --ignored --nocapture`。走的是与界面完全相同的 ffprobe → mediainfo 链路。
    #[test]
    #[ignore]
    fn analyze_a_real_media_file() {
        let path = std::env::var("VIDEO_TOOLBOX_TEST_MEDIA")
            .expect("set VIDEO_TOOLBOX_TEST_MEDIA to a video file");
        let tools = super::Tools {
            ffprobe: crate::tools::detect(crate::tools::Tool::Ffprobe),
            mediainfo: crate::tools::detect(crate::tools::Tool::Mediainfo),
        };
        let entry = super::analyze(std::path::Path::new(&path), &tools).expect("analyze");
        println!("{entry:#?}");
    }

    fn entry(
        container: &str,
        video: Option<(u32, u32, &str, u32)>,
        audio: &[(&str, u32, u64)],
    ) -> MediaEntry {
        let info = MediaInfo {
            container: container.to_string(),
            video: video.map(|(width, height, codec, bit_depth)| VideoStream {
                codec: codec.to_string(),
                width: Some(width),
                height: Some(height),
                bit_depth,
            }),
            audio: audio
                .iter()
                .map(|(codec, sample_rate, bit_rate)| AudioStream {
                    codec: codec.to_string(),
                    sample_rate: Some(*sample_rate),
                    bit_rate: Some(*bit_rate),
                })
                .collect(),
        };
        build_entry(Path::new("C:\\videos\\a.mkv"), info).expect("entry")
    }

    #[test]
    fn info_tag_follows_the_get_mediainfo_spelling() {
        let built = entry(
            "MKV",
            Some((1920, 1080, "HEVC", 10)),
            &[("AAC", 48000, 640_000)],
        );
        assert_eq!(built.tag, "1080p HEVC-10bit AAC");
        assert_eq!(built.resolution, "1920×1080 10bit");
        assert_eq!(built.audio_meta, "48 kHz · 640 kb/s");
        assert_eq!(built.file_name, "a.mkv");
        // 右键「打开目录」要靠这个完整路径定位到源文件。
        assert_eq!(built.path, std::path::Path::new(r"C:\videos\a.mkv"));
    }

    #[test]
    fn multiple_audio_tracks_join_with_a_plus() {
        let built = entry(
            "MKV",
            Some((1920, 1080, "AVC", 8)),
            &[("FLAC", 48000, 1_411_000), ("AAC", 48000, 192_000)],
        );
        assert_eq!(built.tag, "1080p AVC-8bit FLAC + AAC");
        assert_eq!(built.audio_meta, "48 kHz · 1411 kb/s");
    }

    #[test]
    fn audio_only_files_get_the_n_a_prefix() {
        let built = entry("MP3", None, &[("MP3", 44100, 320_000)]);
        assert_eq!(built.tag, "N/A N/A MP3");
        assert_eq!(built.resolution, "—");
    }

    #[test]
    fn pix_fmt_bit_depth_handles_both_spellings() {
        assert_eq!(bit_depth_from_pix_fmt("yuv420p10le"), Some(10));
        assert_eq!(bit_depth_from_pix_fmt("yuv420p"), None);
        assert_eq!(bit_depth_from_pix_fmt("p010le"), Some(10));
        assert_eq!(bit_depth_from_pix_fmt("yuv444p16le"), Some(16));
        assert_eq!(bit_depth_from_pix_fmt("nv12"), None);
    }

    #[test]
    fn bit_rates_above_4_gbps_are_kept() {
        let stream = json!({"bit_rate": "5000000000"});
        assert_eq!(super::stream_bit_rate(&stream), Some(5_000_000_000));
        assert_eq!(super::format_bit_rate(5_000_000_000), "5000000 kb/s");
    }

    #[test]
    fn sample_rates_and_bit_rates_are_human_readable() {
        assert_eq!(format_sample_rate(48_000), "48 kHz");
        assert_eq!(format_sample_rate(44_100), "44.1 kHz");
        assert_eq!(format_sample_rate(22_050), "22.05 kHz");
        assert_eq!(format_bit_rate(640_000), "640 kb/s");
    }

    #[test]
    fn containers_are_normalized_from_ffprobe_names() {
        assert_eq!(
            container_from_ffprobe("mov,mp4,m4a,3gp,3g2,mj2", "mp4"),
            "MP4"
        );
        assert_eq!(container_from_ffprobe("matroska,webm", "mkv"), "MKV");
        assert_eq!(container_from_ffprobe("matroska,webm", "webm"), "WEBM");
        assert_eq!(container_from_ffprobe("mpegts", "ts"), "TS");
    }

    #[test]
    fn merge_only_fills_missing_audio_fields() {
        let mut target = MediaInfo {
            container: "MKV".to_string(),
            video: None,
            audio: vec![AudioStream {
                codec: "AAC".to_string(),
                sample_rate: Some(48_000),
                bit_rate: None,
            }],
        };
        let extra = MediaInfo {
            container: "MP4".to_string(),
            video: None,
            audio: vec![AudioStream {
                codec: "MP3".to_string(),
                sample_rate: Some(44_100),
                bit_rate: Some(192_000),
            }],
        };
        merge_missing(&mut target, extra);
        // 已有的值不覆盖，缺的才补。
        assert_eq!(target.container, "MKV");
        assert_eq!(target.audio[0].codec, "AAC");
        assert_eq!(target.audio[0].sample_rate, Some(48_000));
        assert_eq!(target.audio[0].bit_rate, Some(192_000));
    }

    #[test]
    fn audio_bit_rate_falls_back_to_the_matroska_bps_tag() {
        let json = json!({
            "streams": [
                {
                    "codec_type": "audio",
                    "codec_name": "aac",
                    "sample_rate": "48000",
                    "tags": { "BPS": "127312" }
                }
            ],
            "format": { "format_name": "matroska,webm" }
        });
        let info = parse_ffprobe(&json, Path::new("a.mkv"));
        assert_eq!(info.audio[0].bit_rate, Some(127_312));
    }

    #[test]
    fn ffprobe_json_is_parsed_without_cover_art_as_the_video_stream() {
        let json = json!({
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "mjpeg",
                    "width": 600,
                    "height": 600,
                    "disposition": { "attached_pic": 1 }
                },
                {
                    "codec_type": "video",
                    "codec_name": "hevc",
                    "width": 3840,
                    "height": 2160,
                    "pix_fmt": "yuv420p10le"
                },
                {
                    "codec_type": "audio",
                    "codec_name": "flac",
                    "sample_rate": "48000",
                    "bit_rate": "1411200"
                }
            ],
            "format": { "format_name": "matroska,webm" }
        });
        let info = parse_ffprobe(&json, Path::new("a.mkv"));
        assert_eq!(info.container, "MKV");
        let video = info.video.expect("video stream");
        assert_eq!(video.codec, "HEVC");
        assert_eq!(video.width, Some(3840));
        assert_eq!(video.bit_depth, 10);
        assert_eq!(info.audio.len(), 1);
        assert_eq!(info.audio[0].codec, "FLAC");
    }
}
