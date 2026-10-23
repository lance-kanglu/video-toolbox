//! 转换任务的预设、源文件探测、ffmpeg 命令行与批量执行。
//!
//! 预设与 ffmpeg 参数口径参考 Batch-Encode：SVT-AV1 / H.264 / H.265 三种预设，
//! CRF、编码速度与像素格式随预设重置，音频可选 AAC 重编码或直接复制原音轨。
//!
//! 一次批量转换跑在一个后台线程里，逐个文件起 ffmpeg 子进程。进度经
//! `-progress pipe:1` 的 `out_time_us` / `speed` 解析，命令回显经共享的
//! [`BatchState`] 回到界面；有变化时经 `ProgressSignal` 唤醒界面读快照，不在回调里碰 GPUI。

use serde_json::Value;
use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use crate::session::{LockExt, ProgressSignal, SessionCore};

/// 预设下拉菜单的文字，顺序与 [`PRESETS`] 一致。
pub const PRESET_LABELS: [&str; 3] = ["SVT-AV1 压制", "H.264 压制", "H.265 压制"];
/// 音频下拉菜单的文字：第一项是 AAC 重编码，第二项是复制原音轨。
pub const AUDIO_LABELS: [&str; 2] = ["AAC 重编码", "复制原音轨"];

/// SVT-AV1 的速度档：0 最慢、13 最快。
const AV1_SPEEDS: &[&str] = &[
    "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10", "11", "12", "13",
];
/// x264 / x265 的速度档。
const X26X_SPEEDS: &[&str] = &[
    "ultrafast",
    "superfast",
    "veryfast",
    "faster",
    "fast",
    "medium",
    "slow",
    "slower",
    "veryslow",
];
const PIX_FMT_8: &[&str] = &["8 位 (yuv420p)"];
const PIX_FMT_8_10: &[&str] = &["8 位 (yuv420p)", "10 位 (yuv420p10le)"];
const PIX_FMT_VALUES_8: &[&str] = &["yuv420p"];
const PIX_FMT_VALUES_8_10: &[&str] = &["yuv420p", "yuv420p10le"];

/// 命令回显最多保留的字节数：超出后从最旧的行开始丢。
const ECHO_LIMIT: usize = 24 * 1024;
/// 失败时留在内存里的 stderr 行数。
const STDERR_TAIL: usize = 8;
/// 进度时间戳的合理上限 (30 天)：`-progress` 偶发 INT64_MIN 哨兵，不能拿它算剩余时间。
const MAX_PROGRESS_SECONDS: f64 = 30. * 24. * 3600.;
/// 等待子进程与轮询终止标志的间隔。
const CANCEL_POLL: Duration = Duration::from_millis(100);
/// 抽取内封字幕的预算：与探测同一口径，坏文件或网络盘卡住时不能把批次拖死。
const SUBTITLE_TIMEOUT: Duration = Duration::from_secs(120);
/// 进度持续这么久没有一行更新就判定转换停滞：ffmpeg 卡在网络盘或死锁时，
/// 不能让它把整个批次永远挂在「转换中」。
const STALL_TIMEOUT: Duration = Duration::from_secs(300);
/// 临时字幕文件的序号：与进程号拼在一起，避免同一进程内重名。
static TEMP_SUBTITLE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 一种视频编码预设；字段口径照 Batch-Encode 的 `VideoPreset`。
pub struct PresetSpec {
    pub label: &'static str,
    pub codec: &'static str,
    pub crf_default: u32,
    pub crf_min: u32,
    pub crf_max: u32,
    /// 速度下拉菜单的选项与默认下标。
    pub speeds: &'static [&'static str],
    pub speed_default: usize,
    /// 像素格式下拉菜单的选项 (显示名) 与对应的 ffmpeg 值。
    pub pix_fmt_labels: &'static [&'static str],
    pub pix_fmt_values: &'static [&'static str],
    pub pix_fmt_default: usize,
    /// 追加到 ffmpeg 命令行的固定参数，例如 AV1 的 `-g 240`。
    pub extra_args: &'static [&'static str],
}

pub const PRESETS: [PresetSpec; 3] = [
    PresetSpec {
        label: PRESET_LABELS[0],
        codec: "libsvtav1",
        crf_default: 30,
        crf_min: 0,
        crf_max: 63,
        speeds: AV1_SPEEDS,
        speed_default: 7,
        pix_fmt_labels: PIX_FMT_8_10,
        pix_fmt_values: PIX_FMT_VALUES_8_10,
        pix_fmt_default: 1,
        extra_args: &["-g", "240"],
    },
    PresetSpec {
        label: PRESET_LABELS[1],
        codec: "libx264",
        crf_default: 23,
        crf_min: 0,
        crf_max: 51,
        speeds: X26X_SPEEDS,
        speed_default: 5,
        pix_fmt_labels: PIX_FMT_8,
        pix_fmt_values: PIX_FMT_VALUES_8,
        pix_fmt_default: 0,
        extra_args: &[],
    },
    PresetSpec {
        label: PRESET_LABELS[2],
        codec: "libx265",
        crf_default: 26,
        crf_min: 0,
        crf_max: 51,
        speeds: X26X_SPEEDS,
        speed_default: 5,
        pix_fmt_labels: PIX_FMT_8_10,
        pix_fmt_values: PIX_FMT_VALUES_8_10,
        pix_fmt_default: 0,
        extra_args: &[],
    },
];

/// 取下标的预设；越界时落到第一项，界面与引擎都不会因为一个坏下标停摆。
pub fn preset(index: usize) -> &'static PresetSpec {
    PRESETS.get(index).unwrap_or(&PRESETS[0])
}

/// 音频处理方式。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AudioMode {
    /// AAC 重编码，码率取界面上的输入框。
    #[default]
    Aac,
    /// 直接复制原音轨。
    Copy,
}

impl AudioMode {
    pub fn from_index(index: usize) -> Self {
        if index == 1 { Self::Copy } else { Self::Aac }
    }
}

/// 一条内封软字幕。
///
/// `ordinal` 是字幕流序号 (0 起，只数字幕流)，也就是 `subtitles` 滤镜的 `si` 参数；
/// 不能用文件的绝对流索引，含附件字体等非媒体流时会对不上。
#[derive(Clone, Debug)]
pub struct SubtitleTrack {
    /// 字幕流序号，0 起。
    pub ordinal: usize,
    pub label: String,
    /// ffmpeg 的 codec 名；路径里有单引号时按它选临时文件的扩展名与转码方式。
    pub codec: String,
    /// 是否为文本字幕：PGS 这类图形字幕无法用 `subtitles` 滤镜烧录。
    pub text: bool,
}

/// 一次探测拿到的转换所需信息。
#[derive(Clone, Debug, Default)]
pub struct SourceInfo {
    /// 秒；拿不到时长时这一行无法计算进度，界面会把它标记为失败。
    pub duration: Option<f64>,
    pub subtitles: Vec<SubtitleTrack>,
}

/// 一次转换的全部参数快照，点「开始」时从界面取值冻结。
#[derive(Clone, Debug)]
pub struct ConvertParams {
    pub preset: usize,
    pub crf: u32,
    pub speed: String,
    /// ffmpeg 的像素格式值 (`yuv420p` / `yuv420p10le`)。
    pub pix_fmt: String,
    pub audio: AudioMode,
    pub audio_bitrate: String,
    pub faststart: bool,
}

/// 表格里一行的状态；界面轮询后直接按它渲染。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ConvertStatus {
    #[default]
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
    Cancelled,
}

impl ConvertStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "等待中",
            Self::Running => "转换中",
            Self::Done => "完成",
            Self::Failed => "失败",
            Self::Skipped => "已存在，跳过",
            Self::Cancelled => "已中止",
        }
    }
}

/// 一行转换任务的共享状态：后台线程写，界面读。
#[derive(Clone, Debug, Default)]
pub struct RowState {
    pub status: ConvertStatus,
    /// 0 ~ 100。
    pub progress: f32,
    /// 形如 `1.23x`。
    pub speed: String,
    /// 形如 `3:20`。
    pub remaining: String,
    /// 失败原因，最多是 stderr 最后几行。
    pub error: String,
    /// 每次变化自增，界面据此决定要不要重绘。
    pub revision: u64,
}

impl RowState {
    /// 重置成「等待中」，开始一批新任务时用。
    pub fn reset(&mut self) {
        self.status = ConvertStatus::Pending;
        self.progress = 0.;
        self.speed.clear();
        self.remaining.clear();
        self.error.clear();
        self.revision += 1;
    }
}

/// 一批转换的共享状态：命令回显与结束标志。
#[derive(Default)]
pub struct BatchState {
    pub echo: String,
    pub echo_revision: u64,
    /// 用户点了「暂停」：当前文件跑完后停下，剩余文件保持等待。
    pub paused: bool,
    pub finished: bool,
    /// 有变化就 bump；UI 侧 await 这个信号，不再定时轮询。
    pub signal: ProgressSignal,
}

/// 界面侧的一批转换会话：任务号、暂停 / 中止标记、结束只收一次。
///
/// 纯状态机，不碰 GPUI 控件；页面只把 [`ConvertSession::poll`] 的返回值映射成画面。
#[derive(Default)]
pub struct ConvertSession {
    core: SessionCore,
    pausing: bool,
}

/// 一次转换轮询快照该怎样处理。
pub enum BatchPoll {
    /// 旧批次的迟到快照，直接丢弃。
    Ignore,
    /// 批次还在跑。
    Continue,
    /// 批次已结束；`cancelled` 表示用户点过中止。
    Finish { cancelled: bool },
}

impl ConvertSession {
    /// 开始新一批：分配新编号，暂停 / 中止标记归零。
    pub fn start(&mut self) -> u64 {
        self.pausing = false;
        self.core.start()
    }

    pub fn active(&self) -> Option<u64> {
        self.core.active()
    }

    pub fn running(&self) -> bool {
        self.core.active().is_some()
    }

    pub fn pausing(&self) -> bool {
        self.pausing
    }

    pub fn cancelled(&self) -> bool {
        self.core.is_terminating()
    }

    /// 点「暂停」：没有任务、已在暂停中或已中止时返回 `false`。
    pub fn request_pause(&mut self) -> bool {
        if self.core.active().is_none() || self.pausing || self.core.is_terminating() {
            return false;
        }
        self.pausing = true;
        true
    }

    /// 点「中止」：没有任务或已经中止时返回 `false`。
    pub fn request_abort(&mut self) -> bool {
        self.core.request_cancel()
    }

    /// 收一次轮询结果；旧编号与结束后的重复轮询都返回 [`BatchPoll::Ignore`]。
    pub fn poll(&mut self, id: u64, finished: bool) -> BatchPoll {
        if self.core.active() != Some(id) {
            return BatchPoll::Ignore;
        }
        if !finished {
            return BatchPoll::Continue;
        }
        let cancelled = self.core.is_terminating();
        self.core.finish();
        self.pausing = false;
        BatchPoll::Finish { cancelled }
    }

    /// 收尾兜底：任务号与暂停 / 中止标记一起清掉；重复调用无副作用。
    pub fn finish(&mut self) {
        self.core.finish();
        self.pausing = false;
    }
}

/// 一个待转换的文件。
pub struct ConvertJob {
    /// 与表格行共享的进度状态。
    pub row: Arc<Mutex<RowState>>,
    pub source: PathBuf,
    pub output: PathBuf,
    pub duration: Option<f64>,
    pub subtitle: Option<SubtitleTrack>,
}

/// 探测源文件的内封字幕与时长；转换链路只认 ffprobe。
///
/// 走 [`crate::probe::run`] 的超时与管道读取逻辑：假 ffprobe 挂起时 120 秒内必须
/// 返回错误，而不是让转换页永远停在「正在分析」。
pub fn probe_source(ffprobe: &Path, path: &Path) -> Result<SourceInfo, String> {
    let args = [
        "-v",
        "error",
        "-show_streams",
        "-show_format",
        "-of",
        "json",
    ];
    let stdout = crate::probe::run(ffprobe, &args, path)
        .map_err(|error| format!("ffprobe 调用失败：{error}"))?;
    let text = String::from_utf8_lossy(&stdout);
    let text = text.trim_start_matches('\u{feff}').trim();
    let json: Value =
        serde_json::from_str(text).map_err(|error| format!("ffprobe 输出不是 JSON ({error})"))?;
    Ok(parse_source(&json))
}

/// 从 ffprobe 的 JSON 里取时长与字幕流。
fn parse_source(json: &Value) -> SourceInfo {
    let duration = json
        .pointer("/format/duration")
        .and_then(seconds)
        .or_else(|| {
            json.get("streams")
                .and_then(Value::as_array)
                .and_then(|streams| {
                    streams
                        .iter()
                        .filter_map(|stream| stream.get("duration").and_then(seconds))
                        .reduce(f64::max)
                })
        });

    let mut subtitles = Vec::new();
    if let Some(streams) = json.get("streams").and_then(Value::as_array) {
        for stream in streams {
            if stream.get("codec_type").and_then(Value::as_str) != Some("subtitle") {
                continue;
            }
            let ordinal = subtitles.len();
            let codec = stream
                .get("codec_name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let language = tag(stream, "language");
            let title = tag(stream, "title");
            subtitles.push(SubtitleTrack {
                ordinal,
                label: subtitle_label(&title, &language, &codec, ordinal),
                codec: codec.clone(),
                text: is_text_subtitle(&codec),
            });
        }
    }
    SourceInfo {
        duration: duration.filter(|value| *value > 0.),
        subtitles,
    }
}

/// 构造一条完整的 ffmpeg 命令行参数。
pub fn build_args(
    params: &ConvertParams,
    source: &Path,
    output: &Path,
    subtitle: Option<(&Path, usize)>,
) -> Vec<String> {
    let spec = preset(params.preset);
    let mut args: Vec<String> = vec![
        "-y".to_string(),
        "-i".to_string(),
        source.display().to_string(),
    ];

    if let Some((path, ordinal)) = subtitle {
        args.push("-vf".to_string());
        args.push(subtitles_filter(path, ordinal));
    }

    // 字幕在滤镜里烧进画面，封装层不再带字幕轨。
    args.extend([
        "-map".to_string(),
        "0:v:0".to_string(),
        "-map".to_string(),
        "0:a:0?".to_string(),
        "-sn".to_string(),
    ]);
    args.extend([
        "-c:v".to_string(),
        spec.codec.to_string(),
        "-preset".to_string(),
        params.speed.clone(),
        "-crf".to_string(),
        params.crf.clamp(spec.crf_min, spec.crf_max).to_string(),
    ]);
    args.extend(spec.extra_args.iter().map(|arg| arg.to_string()));
    args.extend(["-pix_fmt".to_string(), params.pix_fmt.clone()]);
    if spec.codec == "libx265" {
        // 不写 hvc1 时 QuickTime 与部分播放器认不出 HEVC 轨。
        args.extend(["-tag:v".to_string(), "hvc1".to_string()]);
    }
    match params.audio {
        AudioMode::Aac => {
            let bitrate = if params.audio_bitrate.trim().is_empty() {
                "128k".to_string()
            } else {
                params.audio_bitrate.clone()
            };
            args.extend([
                "-c:a".to_string(),
                "aac".to_string(),
                "-b:a".to_string(),
                bitrate,
            ]);
        }
        AudioMode::Copy => args.extend(["-c:a".to_string(), "copy".to_string()]),
    }
    if params.faststart {
        args.extend(["-movflags".to_string(), "+faststart".to_string()]);
    }
    args.extend([
        "-progress".to_string(),
        "pipe:1".to_string(),
        "-nostats".to_string(),
        "-loglevel".to_string(),
        "warning".to_string(),
    ]);
    args.push(output.display().to_string());
    args
}

/// 字幕烧录滤镜：`subtitles='路径':si=字幕流序号`。
pub fn subtitles_filter(path: &Path, ordinal: usize) -> String {
    format!(
        "subtitles={}:si={}",
        escape_filter_path(&path.display().to_string()),
        ordinal
    )
}

/// 滤镜图里的文件名：反斜杠换正斜杠、`:` 与 `'` 转义，整段用单引号包住。
fn escape_filter_path(path: &str) -> String {
    let value = path.replace('\\', "/");
    let value = value.replace('\'', "\\'");
    let value = value.replace(':', "\\:");
    format!("'{value}'")
}

/// 输出文件：源文件名后加 `_结果`，扩展名换成 `.mp4`。
///
/// `output_dir` 为 `None` 表示输出到源目录 (界面上勾了「输出到源目录」)。
pub fn output_path(source: &Path, output_dir: Option<&Path>) -> PathBuf {
    let dir = match output_dir {
        Some(dir) => dir.to_path_buf(),
        None => source
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from(".")),
    };
    let stem = source
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "output".to_string());
    dir.join(format!("{stem}_结果.mp4"))
}

/// 输出路径在一批转换里的去重键：Windows 文件名不区分大小写。
fn output_key(path: &Path) -> String {
    path.to_string_lossy().to_ascii_lowercase()
}

/// 给一批转换分配互不相同的输出路径。
///
/// 两个源文件同名 (例如 `A/01.mkv` 与 `B/01.mp4`) 且输出到同一目录时，
/// 后一个改用 `<源目录名>_<文件名>_结果.mp4`；源目录名也撞了再追加 ` (2)`。
/// 没有碰撞时返回 [`output_path`] 的原结果，单文件行为不变。
///
/// 这里只保证同一批内不撞；目标已存在时仍由调用方按「已存在，跳过」处理。
pub fn unique_output_path(
    source: &Path,
    output_dir: Option<&Path>,
    used: &mut HashSet<String>,
) -> PathBuf {
    let base = output_path(source, output_dir);
    if used.insert(output_key(&base)) {
        return base;
    }

    let stem = base
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_default();
    let parent = source
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().trim().to_string())
        .filter(|name| !name.is_empty());
    if let Some(parent) = parent {
        let candidate = base.with_file_name(format!("{parent}_{stem}.mp4"));
        if used.insert(output_key(&candidate)) {
            return candidate;
        }
    }

    // 源目录名也相同：追加序号，最多试 1000 次。
    for index in 2..1000 {
        let candidate = base.with_file_name(format!("{stem} ({index}).mp4"));
        if used.insert(output_key(&candidate)) {
            return candidate;
        }
    }
    base
}

/// 起一个后台线程跑完整批任务；返回后由界面轮询 [`BatchState`] 与各行的 [`RowState`]。
pub fn spawn_batch(
    ffmpeg: PathBuf,
    params: ConvertParams,
    jobs: Vec<ConvertJob>,
    state: Arc<Mutex<BatchState>>,
    cancel: Arc<AtomicBool>,
    pause: Arc<AtomicBool>,
) {
    let total = jobs.len();
    crate::logger::info(format!("转换开始：{total} 个文件"));
    // 上次运行被强杀时可能留下 `.part` 与临时字幕：开跑前先清掉，避免半成品
    // 被当成成品，也避免 %TEMP% 无限积累。
    clean_stale_subtitle_temps();
    for job in &jobs {
        let _ = std::fs::remove_file(part_path(&job.output));
    }
    std::thread::spawn(move || {
        push_echo(&state, format!("开始批量转换，共 {total} 个文件"));

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut done = 0usize;
            let mut failed = 0usize;
            let mut cancelled = 0usize;
            let mut processed = 0usize;
            for job in jobs {
                if cancel.load(Ordering::SeqCst) {
                    set_row(&job.row, |row| {
                        row.status = ConvertStatus::Cancelled;
                        row.speed.clear();
                        row.remaining.clear();
                        row.revision += 1;
                    });
                    bump_state(&state);
                    cancelled += 1;
                    processed += 1;
                    continue;
                }
                // 暂停只在两个文件的边界上生效：当前文件已经跑完，才轮到它。
                if pause.load(Ordering::SeqCst) {
                    break;
                }
                match run_job(&ffmpeg, &params, job, &state, &cancel, STALL_TIMEOUT) {
                    ConvertStatus::Done => done += 1,
                    ConvertStatus::Failed => failed += 1,
                    ConvertStatus::Cancelled => cancelled += 1,
                    _ => {}
                }
                processed += 1;
                if pause.load(Ordering::SeqCst) {
                    break;
                }
            }
            (done, failed, cancelled, processed)
        }));

        let (paused, summary) = match result {
            Ok((done, failed, cancelled, processed)) => {
                let paused = pause.load(Ordering::SeqCst)
                    && !cancel.load(Ordering::SeqCst)
                    && processed < total;
                if paused {
                    let remaining = total.saturating_sub(processed);
                    let summary = format!(
                        "批量转换已暂停：完成 {done} 个，失败 {failed} 个，剩余 {remaining} 个等待继续"
                    );
                    crate::logger::warn(&summary);
                    (true, summary)
                } else if cancelled > 0 {
                    let summary = format!(
                        "批量转换已中止：完成 {done} 个，失败 {failed} 个，中止 {cancelled} 个"
                    );
                    crate::logger::warn(&summary);
                    (false, summary)
                } else {
                    let summary = format!("批量转换结束：成功 {done} 个，失败 {failed} 个");
                    crate::logger::info(&summary);
                    (false, summary)
                }
            }
            Err(payload) => {
                // hook 已记录位置与 backtrace；payload 里的消息再单独留一条。
                let reason = crate::logger::panic_payload(&*payload);
                crate::logger::error(format!("转换线程异常退出：{reason}"));
                (false, "转换线程异常退出".to_string())
            }
        };
        push_echo(&state, summary);

        {
            let mut guard = state.lock_recovered();
            guard.paused = paused;
            guard.finished = true;
            guard.signal.bump();
        }
    });
}

/// 临时字幕文件：离开作用域时删掉，成功、失败、中止都不留垃圾。
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// 转换中的输出文件名：`<成品>.part`，编码成功后才改名成成品。
fn part_path(output: &Path) -> PathBuf {
    let mut part = output.as_os_str().to_os_string();
    part.push(".part");
    PathBuf::from(part)
}

/// ffmpeg 子进程守卫：`run_job` panic 或提前 return 时也把子进程收掉，
/// 不让它继续在后台烧 CPU 写盘。正常路径已经 wait 过，`try_wait` 看到的是已退出。
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// 转换输出必须是有效 MP4：ffmpeg 退出 0 也可能留下垃圾或空文件。
fn output_looks_like_mp4(path: &Path) -> bool {
    use std::io::Read as _;
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 8];
    if file.read_exact(&mut head).is_err() {
        return false;
    }
    &head[4..8] == b"ftyp"
}

/// 等待 ffmpeg 的出口：正常退出、用户中止、看门狗判定停滞、等待本身失败。
enum WaitExit {
    Exited,
    Cancelled,
    Stalled,
    Failed(String),
}

/// 看门狗文案：秒数超过一分钟时换算成分钟，日志与界面都更好读。
fn stall_message(timeout: Duration) -> String {
    let seconds = timeout.as_secs();
    let span = if seconds >= 60 {
        format!("{} 分钟", seconds / 60)
    } else {
        format!("{seconds} 秒")
    };
    format!("转换停滞：{span}没有进度更新，已终止 FFmpeg")
}

/// 当前时间的毫秒表示，只用来做「多久没动静」的差值。
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// 上次异常退出 (被杀 / 崩溃) 留下的临时字幕：只清理 24 小时前的。
///
/// 文件名里带 pid，但 pid 会被复用，没法凭它判断文件是不是还在用；用时间兜底，
/// 既不会碰到另一个实例正在用的临时文件，也不会让它们无限积累。
fn clean_stale_subtitle_temps() {
    const STALE_AFTER: Duration = Duration::from_secs(24 * 3600);
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("video-toolbox-sub-") {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|meta| meta.modified()) else {
            continue;
        };
        let Ok(age) = now.duration_since(modified) else {
            continue;
        };
        if age >= STALE_AFTER {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// 字幕提取的两种失败：用户中止与真失败对应不同的行状态，不能混成一句「失败」。
enum ExtractFailure {
    Cancelled,
    Failed(String),
}

/// 源文件路径里有单引号时，`subtitles` 滤镜的引号转义在 Windows 上会被命令行层再剥一次。
/// 这种少见路径改用「先把选中字幕抽到临时文件，再烧录临时文件」：临时文件名只含 ASCII，
/// 滤镜不需要再处理原路径里的引号。
///
/// 提取本身也走 [`crate::probe::run_cancellable`]：限时 120 秒，等待期间每 50 毫秒看
/// 一次终止开关，卡住或点了中止都会 kill 子进程，不会让整批转换永远停在「转换中」。
fn extract_subtitle(
    ffmpeg: &Path,
    source: &Path,
    track: &SubtitleTrack,
    state: &Arc<Mutex<BatchState>>,
    cancel: &Arc<AtomicBool>,
) -> Result<PathBuf, ExtractFailure> {
    let (extension, copy) = subtitle_temp_format(&track.codec);
    let path = std::env::temp_dir().join(format!(
        "video-toolbox-sub-{}-{}.{extension}",
        std::process::id(),
        TEMP_SUBTITLE_COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let args: Vec<String> = vec![
        "-y".to_string(),
        "-v".to_string(),
        "error".to_string(),
        "-i".to_string(),
        source.display().to_string(),
        "-map".to_string(),
        format!("0:s:{}", track.ordinal),
        "-c:s".to_string(),
        if copy {
            "copy".to_string()
        } else {
            "srt".to_string()
        },
        path.display().to_string(),
    ];
    push_echo(state, format!("$ {}", command_line(ffmpeg, &args)));

    // 输出路径已经在参数里，`file` 传 `None`，回显与真正执行的是同一条命令。
    match crate::probe::run_cancellable(
        ffmpeg,
        &args,
        None,
        SUBTITLE_TIMEOUT,
        "字幕提取",
        &|| cancel.load(Ordering::SeqCst),
    ) {
        Ok(crate::probe::RunOutcome::Done(_)) => {}
        Ok(crate::probe::RunOutcome::Cancelled) => {
            let _ = std::fs::remove_file(&path);
            return Err(ExtractFailure::Cancelled);
        }
        Err(message) => {
            let _ = std::fs::remove_file(&path);
            return Err(ExtractFailure::Failed(message));
        }
    }
    if !path.is_file() {
        return Err(ExtractFailure::Failed("没有生成临时字幕文件".to_string()));
    }
    Ok(path)
}

/// 抽取字幕用的容器格式与是否可以直接复制编码。
fn subtitle_temp_format(codec: &str) -> (&'static str, bool) {
    match codec {
        "ass" => ("ass", true),
        "ssa" => ("ssa", true),
        "subrip" => ("srt", true),
        "webvtt" => ("vtt", true),
        // mov_text 与其它文本字幕统一转成 SRT。
        _ => ("srt", false),
    }
}

/// 跑一个文件，返回它的最终状态。
fn run_job(
    ffmpeg: &Path,
    params: &ConvertParams,
    job: ConvertJob,
    state: &Arc<Mutex<BatchState>>,
    cancel: &Arc<AtomicBool>,
    stall_timeout: Duration,
) -> ConvertStatus {
    let name = job
        .source
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| job.source.display().to_string());
    if let Some(parent) = job.output.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // 输出先写 `.part`，成功后再改名：崩溃 / 强杀留下的半成品永远不会以最终文件名
    // 出现，也就不会被「已存在，跳过」当成已完成。
    let output = job.output.clone();
    let part = part_path(&output);
    // 上一次异常退出可能留下同名 `.part`；重跑同一个任务前先清掉。
    let _ = std::fs::remove_file(&part);

    set_row_and_bump(state, &job.row, |row| {
        row.status = ConvertStatus::Running;
        row.progress = 0.;
        row.speed.clear();
        row.remaining.clear();
        row.error.clear();
        row.revision += 1;
    });

    // 绝大多数路径直接烧源文件；路径带单引号时改烧临时抽出的字幕文件。
    let mut temp_subtitle: Option<TempFile> = None;
    let burn = match job.subtitle.as_ref() {
        None => None,
        Some(track) if !job.source.to_string_lossy().contains('\'') => {
            Some((job.source.clone(), track.ordinal))
        }
        Some(track) => {
            push_echo(
                state,
                format!("[{name}] 文件名含单引号，先把字幕提取到临时文件"),
            );
            match extract_subtitle(ffmpeg, &job.source, track, state, cancel) {
                Ok(path) => {
                    temp_subtitle = Some(TempFile(path.clone()));
                    Some((path, 0))
                }
                Err(ExtractFailure::Cancelled) => {
                    set_row_and_bump(state, &job.row, |row| {
                        row.status = ConvertStatus::Cancelled;
                        row.speed.clear();
                        row.remaining.clear();
                        row.revision += 1;
                    });
                    push_echo(state, format!("已中止：{name}"));
                    crate::logger::warn(format!("转换中止：{name}"));
                    return ConvertStatus::Cancelled;
                }
                Err(ExtractFailure::Failed(message)) => {
                    let message = format!("提取字幕失败：{message}");
                    push_echo(state, format!("失败：{name} · {message}"));
                    crate::logger::error(format!("转换失败：{name} · {message}"));
                    set_row_and_bump(state, &job.row, |row| {
                        row.status = ConvertStatus::Failed;
                        row.error = message.clone();
                        row.revision += 1;
                    });
                    return ConvertStatus::Failed;
                }
            }
        }
    };
    let burn = burn
        .as_ref()
        .map(|(path, ordinal)| (path.as_path(), *ordinal));
    let args = build_args(params, &job.source, &part, burn);
    push_echo(state, format!("$ {}", command_line(ffmpeg, &args)));
    // 让临时文件活到 ffmpeg 跑完；提前 return 时也会由 Drop 清掉。
    let _temp_subtitle = temp_subtitle;

    let mut command = Command::new(ffmpeg);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console(&mut command);
    let mut child = match command.spawn() {
        Ok(child) => ChildGuard(child),
        Err(error) => {
            let message = format!("无法启动 FFmpeg ({error})");
            push_echo(state, format!("失败：{name} · {message}"));
            crate::logger::error(format!("转换失败：{name} · {message}"));
            set_row_and_bump(state, &job.row, |row| {
                row.status = ConvertStatus::Failed;
                row.error = message.clone();
                row.revision += 1;
            });
            return ConvertStatus::Failed;
        }
    };

    let tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
    let progress_signal = state.lock_recovered().signal.clone();
    // 看门狗的活动时间戳：进度线程每读到一行就刷新，主循环按它判断「有没有动静」。
    let activity = Arc::new(AtomicU64::new(now_millis()));
    let progress_activity = activity.clone();
    let progress_thread = child.0.stdout.take().map(|stream| {
        let row = job.row.clone();
        let duration = job.duration;
        std::thread::spawn(move || {
            read_progress(stream, row, duration, progress_signal, progress_activity)
        })
    });
    let log_thread = child.0.stderr.take().map(|stream| {
        let state = state.clone();
        let tail = tail.clone();
        let name = name.clone();
        std::thread::spawn(move || read_stderr(stream, state, tail, name))
    });

    let mut exit = WaitExit::Exited;
    loop {
        if cancel.load(Ordering::SeqCst) {
            let _ = child.0.kill();
            exit = WaitExit::Cancelled;
            break;
        }
        match child.0.try_wait() {
            Ok(Some(_)) => break,
            Err(error) => {
                let _ = child.0.kill();
                exit = WaitExit::Failed(format!("等待 FFmpeg 失败 ({error})"));
                break;
            }
            Ok(None) => {}
        }
        // 看门狗：进度线程长时间没有任何新行，说明 ffmpeg 卡住了。
        if now_millis().saturating_sub(activity.load(Ordering::Relaxed))
            >= stall_timeout.as_millis() as u64
        {
            let _ = child.0.kill();
            exit = WaitExit::Stalled;
            break;
        }
        std::thread::sleep(CANCEL_POLL);
    }
    let status = child.0.wait().ok();
    if let Some(handle) = progress_thread {
        let _ = handle.join();
    }
    if let Some(handle) = log_thread {
        let _ = handle.join();
    }

    if let WaitExit::Cancelled = exit {
        // 中止时 ffmpeg 已经写了一半的 `.part` 不能留，否则会一直躺在输出目录里。
        let _ = std::fs::remove_file(&part);
        set_row_and_bump(state, &job.row, |row| {
            row.status = ConvertStatus::Cancelled;
            row.speed.clear();
            row.remaining.clear();
            row.revision += 1;
        });
        push_echo(state, format!("已中止：{name}"));
        crate::logger::warn(format!("转换中止：{name}"));
        return ConvertStatus::Cancelled;
    }

    let exit_message = match exit {
        WaitExit::Stalled => Some(stall_message(stall_timeout)),
        WaitExit::Failed(message) => Some(message),
        _ => None,
    };
    if let Some(message) = exit_message {
        let _ = std::fs::remove_file(&part);
        crate::logger::error(format!("转换失败：{name} · {message}"));
        set_row_and_bump(state, &job.row, |row| {
            row.status = ConvertStatus::Failed;
            row.error = message.clone();
            row.revision += 1;
        });
        push_echo(state, format!("失败：{name} · {message}"));
        return ConvertStatus::Failed;
    }

    let code = status.and_then(|status| status.code()).unwrap_or(-1);
    let part_size = std::fs::metadata(&part).map(|meta| meta.len()).unwrap_or(0);
    if code == 0 && part_size > 0 {
        if !output_looks_like_mp4(&part) {
            let _ = std::fs::remove_file(&part);
            let message = "FFmpeg 已退出，但输出不是有效的 MP4".to_string();
            crate::logger::error(format!("转换失败：{name} · {message}"));
            set_row_and_bump(state, &job.row, |row| {
                row.status = ConvertStatus::Failed;
                row.error = message.clone();
                row.revision += 1;
            });
            push_echo(state, format!("失败：{name} · {message}"));
            return ConvertStatus::Failed;
        }
        // 编码完整跑完才改名：中途崩溃时输出目录里只会剩 `.part`。
        if let Err(error) = std::fs::rename(&part, &output) {
            let message = format!(
                "编码完成但无法替换 {}：{error}；结果保留在 {}",
                output.display(),
                part.display()
            );
            crate::logger::error(format!("转换失败：{name} · {message}"));
            set_row_and_bump(state, &job.row, |row| {
                row.status = ConvertStatus::Failed;
                row.error = message.clone();
                row.revision += 1;
            });
            push_echo(state, format!("失败：{name} · {message}"));
            return ConvertStatus::Failed;
        }
        set_row_and_bump(state, &job.row, |row| {
            row.status = ConvertStatus::Done;
            row.progress = 100.;
            row.speed.clear();
            row.remaining.clear();
            row.revision += 1;
        });
        let output_name = output
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| output.display().to_string());
        push_echo(state, format!("完成：{name} → {output_name}"));
        crate::logger::info(format!("转换完成：{name} → {output_name}"));
        ConvertStatus::Done
    } else {
        // 失败留下的半成品同样删掉，便于用户改完参数后直接重试。
        let _ = std::fs::remove_file(&part);
        let detail = {
            let lines: Vec<String> = tail.lock_recovered().iter().cloned().collect();
            if !lines.is_empty() {
                lines.join("；")
            } else if code == 0 {
                "FFmpeg 已退出，但没有生成输出文件".to_string()
            } else {
                format!("退出码 {code}")
            }
        };
        set_row_and_bump(state, &job.row, |row| {
            row.status = ConvertStatus::Failed;
            row.error = detail.clone();
            row.revision += 1;
        });
        push_echo(state, format!("失败：{name} · {detail}"));
        crate::logger::error(format!("转换失败：{name} · {detail}"));
        ConvertStatus::Failed
    }
}

/// 读 `-progress pipe:1` 的键值流，换算进度、速度与剩余时间。
fn read_progress(
    stream: impl Read,
    row: Arc<Mutex<RowState>>,
    duration: Option<f64>,
    signal: ProgressSignal,
    activity: Arc<AtomicU64>,
) {
    let reader = BufReader::new(stream);
    let mut elapsed: Option<f64> = None;
    let mut speed: Option<f64> = None;
    for line in reader.lines().map_while(Result::ok) {
        // 任何一行都算「ffmpeg 还活着」，看门狗按这个时间戳判断停滞。
        activity.store(now_millis(), Ordering::Relaxed);
        if parse_progress_line(&line, &mut elapsed, &mut speed) {
            let mut row = row.lock_recovered();
            if row.status != ConvertStatus::Running {
                continue;
            }
            apply_progress(&mut row, elapsed, speed, duration);
        }
        // 每处理一行进度就唤醒一次；watch 会把高频更新合并成最新一帧。
        signal.bump();
    }
}

/// 解析一行进度键值；返回这一行是否值得重算进度。
fn parse_progress_line(line: &str, elapsed: &mut Option<f64>, speed: &mut Option<f64>) -> bool {
    if let Some(value) = line.strip_prefix("out_time_us=") {
        // ffmpeg 的 `out_time_ms` 也是微秒 (历史遗留)，两个键按同一口径处理。
        if let Ok(micros) = value.trim().parse::<f64>() {
            *elapsed = Some(micros / 1_000_000.);
            return true;
        }
    }
    if let Some(value) = line.strip_prefix("out_time_ms=")
        && let Ok(micros) = value.trim().parse::<f64>()
    {
        *elapsed = Some(micros / 1_000_000.);
        return true;
    }
    if let Some(value) = line.strip_prefix("speed=") {
        let value = value.trim().trim_end_matches('x');
        if let Ok(parsed) = value.parse::<f64>() {
            *speed = Some(parsed);
            return true;
        }
    }
    false
}

/// 把一次进度快照写进行状态。
fn apply_progress(
    row: &mut RowState,
    elapsed: Option<f64>,
    speed: Option<f64>,
    duration: Option<f64>,
) {
    if let Some(speed) = speed {
        row.speed = format!("{speed:.2}x");
        row.revision += 1;
    }
    let duration = duration.filter(|duration| *duration > 0.);
    if let (Some(elapsed), Some(duration)) = (elapsed, duration) {
        // INT64_MIN 哨兵 (或别的越界值) 直接丢弃：否则剩余时间会变成天文数字。
        if !(0.0..=MAX_PROGRESS_SECONDS).contains(&elapsed) {
            return;
        }
        row.progress = (((elapsed / duration) * 100.) as f32).clamp(0., 99.9);
        if let Some(speed) = speed.filter(|speed| *speed > 0.) {
            row.remaining = format_duration((duration - elapsed).max(0.) / speed);
        }
        row.revision += 1;
    }
}

/// 读 ffmpeg 的 stderr：逐行回显，并留最后几行做失败原因。
fn read_stderr(
    stream: impl Read,
    state: Arc<Mutex<BatchState>>,
    tail: Arc<Mutex<VecDeque<String>>>,
    name: String,
) {
    let reader = BufReader::new(stream);
    for line in reader.lines().map_while(Result::ok) {
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        push_echo(&state, format!("[{name}] {line}"));
        let mut tail = tail.lock_recovered();
        if tail.len() >= STDERR_TAIL {
            tail.pop_front();
        }
        tail.push_back(line.to_string());
    }
}

/// 追加一行回显；超出上限时从最旧的一行开始丢。
fn push_echo(state: &Arc<Mutex<BatchState>>, line: impl AsRef<str>) {
    let mut state = state.lock_recovered();
    state.echo.push_str(line.as_ref());
    state.echo.push('\n');
    state.echo_revision += 1;
    if state.echo.len() > ECHO_LIMIT {
        let mut cut = state.echo.len() - ECHO_LIMIT;
        while cut < state.echo.len() && !state.echo.is_char_boundary(cut) {
            cut += 1;
        }
        let cut = state.echo[cut..]
            .find('\n')
            .map(|offset| cut + offset + 1)
            .unwrap_or(cut);
        state.echo.drain(..cut);
    }
    state.signal.bump();
}

fn bump_state(state: &Arc<Mutex<BatchState>>) {
    state.lock_recovered().signal.bump();
}

fn set_row(row: &Arc<Mutex<RowState>>, update: impl FnOnce(&mut RowState)) {
    update(&mut row.lock_recovered());
}

/// 改一行状态并唤醒 UI；只在 `run_job` 里用，进度线程走自己的信号。
fn set_row_and_bump(
    state: &Arc<Mutex<BatchState>>,
    row: &Arc<Mutex<RowState>>,
    update: impl FnOnce(&mut RowState),
) {
    set_row(row, update);
    bump_state(state);
}

/// 给回显用的命令行：含空白或引号的参数加双引号。
fn command_line(ffmpeg: &Path, args: &[String]) -> String {
    let mut text = format!("$ {}", quote(&ffmpeg.display().to_string()));
    for arg in args {
        text.push(' ');
        text.push_str(&quote(arg));
    }
    text
}

fn quote(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    if arg.contains([' ', '\t', '"']) {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        arg.to_string()
    }
}

/// 秒数转 `m:ss` / `h:mm:ss`，给剩余时间用。
pub fn format_duration(seconds: f64) -> String {
    let total = seconds.max(0.).round() as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn tag(stream: &Value, key: &str) -> String {
    stream
        .get("tags")
        .and_then(|tags| tags.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

fn seconds(value: &Value) -> Option<f64> {
    if let Some(number) = value.as_f64() {
        return Some(number);
    }
    value.as_str()?.trim().parse::<f64>().ok()
}

fn subtitle_label(title: &str, language: &str, codec: &str, ordinal: usize) -> String {
    let mut name = if !title.is_empty() {
        title.to_string()
    } else if !language.is_empty() {
        language_label(language)
    } else {
        format!("字幕 {}", ordinal + 1)
    };
    let codec = subtitle_codec_label(codec);
    if !codec.is_empty() {
        name = format!("{name} ({codec})");
    }
    name
}

fn language_label(language: &str) -> String {
    // 语言标记常带地区后缀 (`zh-Hans` / `en-US`)，按前缀归类即可。
    let language = language.to_ascii_lowercase();
    if language.starts_with("zh") || matches!(language.as_str(), "chi" | "zho" | "chs" | "cht") {
        "中文".to_string()
    } else if language.starts_with("en") || language == "eng" {
        "英文".to_string()
    } else if language.starts_with("ja") || language == "jpn" {
        "日文".to_string()
    } else if language.starts_with("ko") || language == "kor" {
        "韩文".to_string()
    } else {
        language.to_ascii_uppercase()
    }
}

fn subtitle_codec_label(codec: &str) -> String {
    match codec {
        "subrip" => "SRT".to_string(),
        "ass" => "ASS".to_string(),
        "ssa" => "SSA".to_string(),
        "mov_text" => "MOV_TEXT".to_string(),
        "webvtt" => "VTT".to_string(),
        "hdmv_pgs_subtitle" => "PGS".to_string(),
        "dvd_subtitle" => "VOBSUB".to_string(),
        "" => String::new(),
        other => other.to_ascii_uppercase(),
    }
}

fn is_text_subtitle(codec: &str) -> bool {
    !matches!(
        codec,
        "hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle" | "xsub" | "dvb_teletext"
    )
}

/// 窗口子系统没有控制台，子进程若是控制台程序会弹黑窗口。
fn hide_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AudioMode, BatchPoll, ConvertParams, ConvertSession, ConvertStatus, RowState,
        SubtitleTrack, apply_progress, build_args, format_duration, output_path,
        parse_progress_line, parse_source, preset, subtitles_filter, unique_output_path,
    };
    use serde_json::json;
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    fn params() -> ConvertParams {
        ConvertParams {
            preset: 0,
            crf: 30,
            speed: "7".to_string(),
            pix_fmt: "yuv420p10le".to_string(),
            audio: AudioMode::Aac,
            audio_bitrate: "128k".to_string(),
            faststart: true,
        }
    }

    #[test]
    fn pause_finishes_once_and_resume_starts_clean() {
        let mut session = ConvertSession::default();
        assert!(!session.request_pause(), "没有任务时暂停无效");

        let id = session.start();
        assert!(session.running());
        assert!(session.request_pause());
        assert!(!session.request_pause(), "已经在暂停中，不能重复置位");
        assert!(matches!(session.poll(id, false), BatchPoll::Continue));

        match session.poll(id, true) {
            BatchPoll::Finish { cancelled } => assert!(!cancelled),
            _ => panic!("批次结束后应当收尾"),
        }
        assert!(!session.running());
        assert!(!session.pausing(), "结束后暂停状态要清掉");

        // 继续 = 开一批新任务：编号递进，暂停 / 中止标记都是干净的。
        let resumed = session.start();
        assert_ne!(id, resumed);
        assert!(!session.pausing());
        assert!(!session.cancelled());
    }

    #[test]
    fn abort_wins_over_pause_and_stale_batches_are_ignored() {
        let mut session = ConvertSession::default();
        let id = session.start();
        assert!(session.request_pause());
        assert!(session.request_abort());
        assert!(session.cancelled());
        match session.poll(id, true) {
            BatchPoll::Finish { cancelled } => assert!(cancelled, "中止应当压过暂停"),
            _ => panic!("批次结束后应当收尾"),
        }
        assert!(
            matches!(session.poll(id, true), BatchPoll::Ignore),
            "结束后的重复轮询不能再收一次"
        );

        // 新批次开始后，旧批次的快照必须丢弃。
        let first = session.start();
        let second = session.start();
        assert!(matches!(session.poll(first, true), BatchPoll::Ignore));
        assert!(matches!(session.poll(second, false), BatchPoll::Continue));
    }

    #[test]
    fn output_parts_are_suffixed_and_never_overwrite_the_final_name() {
        assert_eq!(
            super::part_path(Path::new(r"D:\out\a_结果.mp4")),
            Path::new(r"D:\out\a_结果.mp4.part")
        );
    }

    /// 成功的任务只留最终文件名，`.part` 改名后不残留。
    #[test]
    #[cfg(windows)]
    fn a_job_writes_to_part_and_renames_on_success() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-part-success-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // 假 ffmpeg：把最后一个参数 (输出路径) 换成一个带 MP4 魔数的桩文件。
        let stub = dir.join("stub.mp4");
        std::fs::write(&stub, b"\0\0\0\x18ftypmp42").unwrap();
        let ffmpeg = dir.join("fake-ffmpeg.cmd");
        std::fs::write(
            &ffmpeg,
            format!(
                concat!(
                    "@echo off\r\n",
                    "setlocal enabledelayedexpansion\r\n",
                    "set \"LAST=\"\r\n",
                    "for %%A in (%*) do set \"LAST=%%~A\"\r\n",
                    "if not \"!LAST!\"==\"\" copy /y \"{}\" \"!LAST!\" >nul\r\n",
                    "exit /b 0\r\n",
                ),
                stub.display()
            ),
        )
        .unwrap();
        let output = dir.join("out_结果.mp4");
        let row = Arc::new(Mutex::new(RowState::default()));
        let state = Arc::new(Mutex::new(super::BatchState::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let job = super::ConvertJob {
            row: row.clone(),
            source: dir.join("source.mkv"),
            output: output.clone(),
            duration: Some(10.),
            subtitle: None,
        };

        let status = super::run_job(
            &ffmpeg,
            &params(),
            job,
            &state,
            &cancel,
            super::STALL_TIMEOUT,
        );
        assert_eq!(
            status,
            ConvertStatus::Done,
            "错误：{}",
            row.lock().unwrap().error
        );
        assert!(output.is_file(), "成功后才有最终文件");
        assert!(output.metadata().unwrap().len() > 0);
        assert!(!super::part_path(&output).exists(), "改名后不能留下 .part");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 失败的任务既不能留下最终文件，也不能留下 `.part`。
    #[test]
    #[cfg(windows)]
    fn a_failed_job_leaves_neither_output_nor_part() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-part-failure-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // 写了一半就退出 1：模拟编码失败留下的半成品。
        let ffmpeg = dir.join("broken-ffmpeg.cmd");
        std::fs::write(
            &ffmpeg,
            concat!(
                "@echo off\r\n",
                "setlocal enabledelayedexpansion\r\n",
                "set \"LAST=\"\r\n",
                "for %%A in (%*) do set \"LAST=%%~A\"\r\n",
                "if not \"!LAST!\"==\"\" echo half > \"!LAST!\"\r\n",
                "exit /b 1\r\n",
            ),
        )
        .unwrap();
        let output = dir.join("out_结果.mp4");
        let row = Arc::new(Mutex::new(RowState::default()));
        let state = Arc::new(Mutex::new(super::BatchState::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let job = super::ConvertJob {
            row: row.clone(),
            source: dir.join("source.mkv"),
            output: output.clone(),
            duration: Some(10.),
            subtitle: None,
        };

        let status = super::run_job(
            &ffmpeg,
            &params(),
            job,
            &state,
            &cancel,
            super::STALL_TIMEOUT,
        );
        assert_eq!(status, ConvertStatus::Failed);
        assert!(!output.exists(), "失败不能留下最终文件");
        assert!(!super::part_path(&output).exists(), "失败后不能留下 .part");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 退出码 0 但输出是文本垃圾：不能改名成成品。
    #[test]
    #[cfg(windows)]
    fn a_garbage_output_is_not_recorded_as_done() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-garbage-output-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let ffmpeg = dir.join("garbage-ffmpeg.cmd");
        std::fs::write(
            &ffmpeg,
            concat!(
                "@echo off\r\n",
                "setlocal enabledelayedexpansion\r\n",
                "set \"LAST=\"\r\n",
                "for %%A in (%*) do set \"LAST=%%~A\"\r\n",
                "if not \"!LAST!\"==\"\" echo not a video > \"!LAST!\"\r\n",
                "exit /b 0\r\n",
            ),
        )
        .unwrap();
        let output = dir.join("out_结果.mp4");
        let row = Arc::new(Mutex::new(RowState::default()));
        let state = Arc::new(Mutex::new(super::BatchState::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let job = super::ConvertJob {
            row: row.clone(),
            source: dir.join("source.mkv"),
            output: output.clone(),
            duration: Some(10.),
            subtitle: None,
        };

        let status = super::run_job(
            &ffmpeg,
            &params(),
            job,
            &state,
            &cancel,
            super::STALL_TIMEOUT,
        );
        assert_eq!(status, ConvertStatus::Failed);
        assert!(
            row.lock().unwrap().error.contains("不是有效的 MP4"),
            "{}",
            row.lock().unwrap().error
        );
        assert!(!output.exists(), "垃圾输出不能留下成品");
        assert!(!super::part_path(&output).exists(), "失败后不能留下 .part");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 退出码 0 但写的是 0 字节文件：同样不能算完成。
    #[test]
    #[cfg(windows)]
    fn a_zero_byte_output_is_not_recorded_as_done() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-empty-output-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let ffmpeg = dir.join("empty-ffmpeg.cmd");
        std::fs::write(
            &ffmpeg,
            concat!(
                "@echo off\r\n",
                "setlocal enabledelayedexpansion\r\n",
                "set \"LAST=\"\r\n",
                "for %%A in (%*) do set \"LAST=%%~A\"\r\n",
                "if not \"!LAST!\"==\"\" copy /y NUL \"!LAST!\" >nul\r\n",
                "exit /b 0\r\n",
            ),
        )
        .unwrap();
        let output = dir.join("out_结果.mp4");
        let row = Arc::new(Mutex::new(RowState::default()));
        let state = Arc::new(Mutex::new(super::BatchState::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let job = super::ConvertJob {
            row: row.clone(),
            source: dir.join("source.mkv"),
            output: output.clone(),
            duration: Some(10.),
            subtitle: None,
        };

        let status = super::run_job(
            &ffmpeg,
            &params(),
            job,
            &state,
            &cancel,
            super::STALL_TIMEOUT,
        );
        assert_eq!(status, ConvertStatus::Failed);
        assert!(
            row.lock().unwrap().error.contains("没有生成输出文件"),
            "{}",
            row.lock().unwrap().error
        );
        assert!(!output.exists());
        assert!(!super::part_path(&output).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 点中止：ffmpeg 被 kill，行状态是「已中止」，不留下成品或 .part。
    #[test]
    #[cfg(windows)]
    fn aborting_a_running_job_kills_ffmpeg_and_clears_the_part() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-abort-job-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // 只在 cmd 里自旋：kill 后管道立刻关闭。
        let ffmpeg = dir.join("hang-ffmpeg.cmd");
        std::fs::write(&ffmpeg, "@echo off\r\n:loop\r\ngoto loop\r\n").unwrap();
        let output = dir.join("out_结果.mp4");
        let row = Arc::new(Mutex::new(RowState::default()));
        let state = Arc::new(Mutex::new(super::BatchState::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let setter = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            setter.store(true, Ordering::SeqCst);
        });
        let job = super::ConvertJob {
            row: row.clone(),
            source: dir.join("source.mkv"),
            output: output.clone(),
            duration: Some(10.),
            subtitle: None,
        };

        let started = Instant::now();
        let status = super::run_job(
            &ffmpeg,
            &params(),
            job,
            &state,
            &cancel,
            super::STALL_TIMEOUT,
        );
        assert_eq!(status, ConvertStatus::Cancelled);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "中止应秒级返回，实际耗时 {:?}",
            started.elapsed()
        );
        assert!(!output.exists(), "中止不能留下成品");
        assert!(!super::part_path(&output).exists(), "中止不能留下 .part");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ffmpeg 卡住不出进度时，看门狗必须自己收尾并把界面从「转换中」放出来。
    #[test]
    #[cfg(windows)]
    fn a_stalled_ffmpeg_is_killed_by_the_watchdog() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-stalled-ffmpeg-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // 只在 cmd 里自旋，不拉子进程：kill 后管道立刻关闭，join 不会卡住。
        let ffmpeg = dir.join("hang-ffmpeg.cmd");
        std::fs::write(
            &ffmpeg,
            "@echo off
:loop
goto loop
",
        )
        .unwrap();
        let output = dir.join("out_结果.mp4");
        let row = Arc::new(Mutex::new(RowState::default()));
        let state = Arc::new(Mutex::new(super::BatchState::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let job = super::ConvertJob {
            row: row.clone(),
            source: dir.join("source.mkv"),
            output: output.clone(),
            duration: Some(10.),
            subtitle: None,
        };

        let started = Instant::now();
        let status = super::run_job(
            &ffmpeg,
            &params(),
            job,
            &state,
            &cancel,
            Duration::from_millis(300),
        );
        assert_eq!(status, ConvertStatus::Failed);
        assert!(
            row.lock().unwrap().error.contains("转换停滞"),
            "错误里应说明停滞：{}",
            row.lock().unwrap().error
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "看门狗应在超时后立即收尾，实际耗时 {:?}",
            started.elapsed()
        );
        assert!(!output.exists(), "停滞不能留下最终文件");
        assert!(!super::part_path(&output).exists(), "停滞不能留下 .part");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_documented_stall_timeout_is_5_minutes() {
        assert_eq!(super::STALL_TIMEOUT.as_secs(), 300);
    }

    #[test]
    fn the_documented_subtitle_timeout_is_120_seconds() {
        assert_eq!(super::SUBTITLE_TIMEOUT.as_secs(), 120);
    }

    /// 字幕提取卡住时点中止：秒级返回 `Cancelled`，临时字幕文件不留。
    #[test]
    #[cfg(windows)]
    fn aborting_a_hung_subtitle_extraction_returns_promptly() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-hung-subtitle-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // 假 ffmpeg：不碰参数，跑一个 4 秒的 ping 模拟「卡在网络盘上」。
        let ffmpeg = dir.join("hang-ffmpeg.cmd");
        std::fs::write(
            &ffmpeg,
            "@echo off\r\nping -n 5 127.0.0.1 >nul\r\nexit /b 0\r\n",
        )
        .unwrap();

        let state = Arc::new(Mutex::new(super::BatchState::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let setter = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            setter.store(true, Ordering::SeqCst);
        });
        let track = SubtitleTrack {
            ordinal: 0,
            label: "测试".to_string(),
            codec: "subrip".to_string(),
            text: true,
        };

        let started = Instant::now();
        let result = super::extract_subtitle(
            &ffmpeg,
            Path::new(r"C:\videos\x.mkv"),
            &track,
            &state,
            &cancel,
        );
        assert!(
            matches!(result, Err(super::ExtractFailure::Cancelled)),
            "中止必须按取消收尾"
        );
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "中止后应秒级返回，实际耗时 {:?}",
            started.elapsed()
        );

        let prefix = format!("video-toolbox-sub-{}-", std::process::id());
        let leftovers = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
            .count();
        assert_eq!(leftovers, 0, "中止后不能留下临时字幕文件");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 用假 ffprobe (一个回固定 JSON 的 .cmd) 跑真实的进程调用与解析链路。
    #[test]
    #[cfg(windows)]
    fn a_fake_ffprobe_feeds_probe_source() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-fake-probe-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let ffprobe = dir.join("fake-ffprobe.cmd");
        std::fs::write(
            &ffprobe,
            concat!(
                "@echo off\r\n",
                "echo {\"streams\":[{\"codec_type\":\"subtitle\",\"codec_name\":\"subrip\",\"tags\":{\"language\":\"zh\",\"title\":\"Test\"}}],\"format\":{\"duration\":\"12.5\",\"format_name\":\"matroska\"}}\r\n",
                "exit /b 0\r\n",
            ),
        )
        .unwrap();
        let source = dir.join("input.mkv");
        std::fs::write(&source, b"not a real video").unwrap();

        let info = super::probe_source(&ffprobe, &source).expect("假 ffprobe 应当成功");
        assert_eq!(info.duration, Some(12.5));
        assert_eq!(info.subtitles.len(), 1);
        assert_eq!(info.subtitles[0].codec, "subrip");
        assert!(info.subtitles[0].text);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn track(ordinal: usize) -> SubtitleTrack {
        SubtitleTrack {
            ordinal,
            label: String::new(),
            codec: "ass".to_string(),
            text: true,
        }
    }

    #[test]
    fn av1_keeps_its_group_of_pictures_and_ten_bit_default() {
        assert_eq!(preset(0).crf_default, 30);
        assert_eq!(preset(0).speed_default, 7);
        assert_eq!(
            preset(0).pix_fmt_values[preset(0).pix_fmt_default],
            "yuv420p10le"
        );
        let args = build_args(&params(), Path::new("a.mkv"), Path::new("a.mp4"), None);
        assert!(args.windows(2).any(|pair| pair == ["-g", "240"]));
        assert!(
            args.windows(2)
                .any(|pair| pair == ["-pix_fmt", "yuv420p10le"])
        );
    }

    #[test]
    fn x265_gets_the_hvc1_tag_and_copy_skips_the_bitrate() {
        let mut params = params();
        params.preset = 2;
        params.speed = "medium".to_string();
        params.pix_fmt = "yuv420p".to_string();
        params.audio = AudioMode::Copy;
        let args = build_args(&params, Path::new("a.mkv"), Path::new("a.mp4"), None);
        assert!(args.windows(2).any(|pair| pair == ["-tag:v", "hvc1"]));
        assert!(args.windows(2).any(|pair| pair == ["-c:a", "copy"]));
        assert!(!args.iter().any(|arg| arg == "-b:a"));
    }

    #[test]
    fn crf_is_clamped_to_the_preset_range() {
        let mut params = params();
        params.crf = 99;
        let args = build_args(&params, Path::new("a.mkv"), Path::new("a.mp4"), None);
        let index = args.iter().position(|arg| arg == "-crf").expect("crf");
        assert_eq!(args[index + 1], "63");
    }

    #[test]
    fn subtitle_filter_uses_the_subtitle_ordinal_and_escapes_the_path() {
        let filter = subtitles_filter(Path::new(r"C:\videos\a.mkv"), 1);
        assert_eq!(filter, "subtitles='C\\:/videos/a.mkv':si=1");

        // 同一个序号从 build_args 走一遍，确认它落在 -vf 的参数里。
        let args = build_args(
            &params(),
            Path::new(r"C:\videos\a.mkv"),
            Path::new("a.mp4"),
            Some((Path::new(r"C:\videos\a.mkv"), track(1).ordinal)),
        );
        let index = args.iter().position(|arg| arg == "-vf").expect("-vf");
        assert_eq!(args[index + 1], filter);
    }

    #[test]
    fn subtitle_filter_keeps_spaces_cjk_and_brackets() {
        // 空格、中文、方括号与等号都是合法文件名：只有 `:` 与 `'` 需要转义。
        assert_eq!(
            subtitles_filter(Path::new(r"C:\视频 素材\a[1]=x.mkv"), 2),
            r"subtitles='C\:/视频 素材/a[1]=x.mkv':si=2"
        );
        assert_eq!(
            subtitles_filter(Path::new(r"C:\it's\a.mkv"), 0),
            r"subtitles='C\:/it\'s/a.mkv':si=0"
        );
    }

    #[test]
    fn output_adds_the_result_suffix() {
        let source = Path::new(r"C:\videos\a.mp4");
        assert_eq!(
            output_path(source, None),
            Path::new(r"C:\videos\a_结果.mp4")
        );
        assert_eq!(
            output_path(Path::new(r"C:\videos\a.mkv"), None),
            Path::new(r"C:\videos\a_结果.mp4")
        );
        assert_eq!(
            output_path(Path::new(r"C:\videos\a.mkv"), Some(Path::new(r"D:\out"))),
            Path::new(r"D:\out\a_结果.mp4")
        );
        // 源文件本身就以「_结果」结尾时继续加，仍然不会覆盖源文件。
        assert_eq!(
            output_path(Path::new(r"C:\videos\a_结果.mp4"), None),
            Path::new(r"C:\videos\a_结果_结果.mp4")
        );
    }

    #[test]
    fn same_named_sources_get_distinct_outputs() {
        let mut used = HashSet::new();
        let first = unique_output_path(
            Path::new(r"C:\A\01.mkv"),
            Some(Path::new(r"D:\out")),
            &mut used,
        );
        let second = unique_output_path(
            Path::new(r"C:\B\01.mp4"),
            Some(Path::new(r"D:\out")),
            &mut used,
        );
        assert_eq!(first, Path::new(r"D:\out\01_结果.mp4"));
        assert_eq!(second, Path::new(r"D:\out\B_01_结果.mp4"));
        assert_ne!(first, second);
    }

    #[test]
    fn same_parent_name_falls_back_to_a_number() {
        let mut used = HashSet::new();
        let output_dir = Some(Path::new(r"D:\out"));
        let first = unique_output_path(Path::new(r"C:\x\A\01.mkv"), output_dir, &mut used);
        let second = unique_output_path(Path::new(r"C:\y\A\01.mp4"), output_dir, &mut used);
        let third = unique_output_path(Path::new(r"C:\z\A\01.mp4"), output_dir, &mut used);
        assert_eq!(first, Path::new(r"D:\out\01_结果.mp4"));
        assert_eq!(second, Path::new(r"D:\out\A_01_结果.mp4"));
        assert_eq!(third, Path::new(r"D:\out\01_结果 (2).mp4"));
        assert_ne!(second, third);
    }

    #[test]
    fn unique_output_keeps_the_plain_name_without_collision() {
        let mut used = HashSet::new();
        assert_eq!(
            unique_output_path(
                Path::new(r"C:\videos\a.mkv"),
                Some(Path::new(r"D:\out")),
                &mut used
            ),
            Path::new(r"D:\out\a_结果.mp4")
        );
    }

    #[test]
    fn progress_lines_drive_percent_speed_and_remaining() {
        let mut row = RowState {
            status: ConvertStatus::Running,
            ..Default::default()
        };
        let mut elapsed = None;
        let mut speed = None;
        assert!(parse_progress_line(
            "out_time_us=30000000",
            &mut elapsed,
            &mut speed
        ));
        assert!(parse_progress_line("speed=2.0x", &mut elapsed, &mut speed));
        apply_progress(&mut row, elapsed, speed, Some(120.));
        assert!((row.progress - 25.).abs() < 0.01);
        assert_eq!(row.speed, "2.00x");
        assert_eq!(row.remaining, "0:45");
    }

    #[test]
    fn the_int64_sentinel_does_not_produce_an_astronomical_remaining() {
        let mut row = RowState {
            status: ConvertStatus::Running,
            progress: 42.,
            ..Default::default()
        };
        apply_progress(
            &mut row,
            Some(-9.223_372_036_854_775e18),
            Some(2.0),
            Some(120.),
        );
        assert_eq!(row.remaining, "", "越界时间戳不能算出剩余时间");
        assert_eq!(row.progress, 42., "越界值不该改动已有进度");

        apply_progress(&mut row, Some(30.), Some(2.0), Some(120.));
        assert_eq!(row.remaining, "0:45");
    }

    #[test]
    fn durations_are_human_readable() {
        assert_eq!(format_duration(0.), "0:00");
        assert_eq!(format_duration(65.), "1:05");
        assert_eq!(format_duration(3725.), "1:02:05");
    }

    /// 手动端到端检查：设置 `VIDEO_TOOLBOX_TEST_MEDIA` 指向一个带内封文本字幕的视频，
    /// 再运行 `cargo test -- --ignored --nocapture convert_a_real_video`。
    /// 走的是与界面完全相同的探测 → 参数构造 → ffmpeg 烧录链路。
    #[test]
    #[ignore = "需要设置 VIDEO_TOOLBOX_TEST_MEDIA 指向带内封字幕的视频"]
    fn convert_a_real_video_with_the_last_subtitle() {
        use super::{
            AudioMode, BatchState, ConvertJob, ConvertParams, ConvertStatus, RowState,
            probe_source, spawn_batch,
        };
        let source = PathBuf::from(
            std::env::var("VIDEO_TOOLBOX_TEST_MEDIA")
                .expect("设置 VIDEO_TOOLBOX_TEST_MEDIA 指向一个带内封字幕的视频"),
        );
        let has_quote = source.to_string_lossy().contains('\'');
        let ffprobe = crate::tools::detect(crate::tools::Tool::Ffprobe).expect("ffprobe");
        let ffmpeg = crate::tools::detect(crate::tools::Tool::Ffmpeg).expect("ffmpeg");
        let info = probe_source(&ffprobe, &source).expect("probe");
        assert!(
            !info.subtitles.is_empty(),
            "测试素材没有内封软字幕，无法核对烧录链路"
        );

        let output_dir = std::env::temp_dir().join("video-toolbox-convert-test");
        let _ = std::fs::remove_dir_all(&output_dir);
        std::fs::create_dir_all(&output_dir).unwrap();
        let output = output_path(&source, Some(&output_dir));
        let _ = std::fs::remove_file(&output);

        let row = Arc::new(Mutex::new(RowState::default()));
        let state = Arc::new(Mutex::new(BatchState::default()));
        let cancel = Arc::new(AtomicBool::new(false));
        let params = ConvertParams {
            preset: 1,
            crf: 30,
            speed: "ultrafast".to_string(),
            pix_fmt: "yuv420p".to_string(),
            audio: AudioMode::Copy,
            audio_bitrate: "128k".to_string(),
            faststart: true,
        };
        spawn_batch(
            ffmpeg,
            params,
            vec![ConvertJob {
                row: row.clone(),
                source,
                output: output.clone(),
                duration: info.duration,
                subtitle: info.subtitles.last().cloned(),
            }],
            state.clone(),
            cancel,
            Arc::new(AtomicBool::new(false)),
        );

        let deadline = Instant::now() + Duration::from_secs(180);
        while Instant::now() < deadline && !state.lock().unwrap().finished {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(state.lock().unwrap().finished, "批量转换没有在超时前结束");

        let row = row.lock().unwrap();
        assert_eq!(row.status, ConvertStatus::Done, "失败原因：{}", row.error);
        drop(row);
        let echo = state.lock().unwrap().echo.clone();
        assert!(echo.contains("-vf"), "回显里应有字幕滤镜参数");
        assert!(echo.contains("完成："), "回显里应有完成提示");
        if has_quote {
            assert!(
                echo.contains("提取到临时文件"),
                "文件名带单引号时应走临时字幕文件回退"
            );
        }
        assert!(
            output
                .metadata()
                .map(|meta| meta.len() > 0)
                .unwrap_or(false),
            "输出文件不存在或为空：{}",
            output.display()
        );
        assert!(
            output
                .file_name()
                .map(|name| name.to_string_lossy().contains("_结果"))
                .unwrap_or(false),
            "输出文件名应带 _结果：{}",
            output.display()
        );
    }

    #[test]
    fn probe_json_collects_subtitles_and_duration() {
        let json = json!({
            "streams": [
                { "index": 0, "codec_type": "video", "codec_name": "hevc" },
                {
                    "index": 1,
                    "codec_type": "subtitle",
                    "codec_name": "ass",
                    "tags": { "language": "zh", "title": "简体中文" }
                },
                {
                    "index": 2,
                    "codec_type": "subtitle",
                    "codec_name": "hdmv_pgs_subtitle",
                    "tags": { "language": "eng" }
                },
                { "index": 3, "codec_type": "subtitle", "codec_name": "subrip" }
            ],
            "format": { "duration": "120.500000" }
        });
        let info = parse_source(&json);
        assert_eq!(info.duration, Some(120.5));
        assert_eq!(info.subtitles.len(), 3);
        assert_eq!(info.subtitles[0].ordinal, 0);
        assert_eq!(info.subtitles[0].label, "简体中文 (ASS)");
        assert!(info.subtitles[0].text);
        assert_eq!(info.subtitles[1].label, "英文 (PGS)");
        assert!(!info.subtitles[1].text);
        assert_eq!(info.subtitles[2].label, "字幕 3 (SRT)");
        // si 按字幕流序号计数，与绝对流索引 (3) 区分开。
        assert_eq!(info.subtitles[2].ordinal, 2);
    }
}
