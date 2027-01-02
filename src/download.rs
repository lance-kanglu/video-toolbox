//! 下载任务的编排与记录持久化。
//!
//! 一次下载是一个独立线程里的 tokio 运行时 (yt-dlp crate 内部 `tokio::spawn`，不能跑在
//! GPUI 的执行器上)：先由 yt-dlp 取元数据，再按选项下载视频 / 音频，需要时调用
//! Whisper 转写、再调用 AI 做总结，最后把文件路径写进记录。
//!
//! 进度只经 [`JobState`] 这一条共享通道回到界面：下载过程中的字节进度来自 yt-dlp 的
//! 事件总线，转写 / 总结是阶段性的常量进度。有变化时经 `ProgressSignal` 唤醒界面读快照，不在回调里碰 GPUI。

use crate::ai;
use crate::config::{AiConfig, VisualCheckMode, WhisperConfig};
use crate::net::{host_matches, host_of, redact_text, redact_urls};
use crate::session::{LockExt, ProgressSignal, SessionCore};
use crate::tools;
use crate::transcript::{self, Segment, TIMED_TRANSCRIPT_FILE};
use crate::whisper::{Transcription, WhisperService};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use yt_dlp::VideoSelection as _;
use yt_dlp::client::deps::{Libraries, LibraryInstaller};
use yt_dlp::events::DownloadEvent;
use yt_dlp::model::selector::{
    AudioCodecPreference, AudioQuality, VideoCodecPreference, VideoQuality,
};
use yt_dlp::{DownloadPriority, DownloadStatus, Downloader};

/// yt-dlp 取元数据的预算；卡住的 yt-dlp 不能让状态栏永远停在「正在解析」。
const METADATA_TIMEOUT: Duration = Duration::from_secs(600);
/// 从合流文件抽音频的预算。
const EXTRACT_AUDIO_TIMEOUT: Duration = Duration::from_secs(600);
/// 在线字幕下载的预算与响应体上限。
const SUBTITLE_TIMEOUT: Duration = Duration::from_secs(120);
const SUBTITLE_MAX_BYTES: usize = 8 * 1024 * 1024;
/// 首次下载 yt-dlp / ffmpeg 的预算：源站卡住时不能让任务永远停在「正在下载…」。
const INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
/// 转写预算的默认值与上限；实际预算按视频时长放宽 (2 倍时长)。
const DEFAULT_TRANSCRIBE_BUDGET: Duration = crate::whisper::TRANSCRIBE_TIMEOUT;
const MAX_TRANSCRIBE_BUDGET: Duration = Duration::from_secs(6 * 3600);
/// 安装期间查看取消开关的间隔。
const INSTALL_POLL: Duration = Duration::from_millis(200);
/// 单条 HTTP 流的响应体硬上限。ureq 的 `timeout_recv_body` 是整个 body 的总预算，
/// 不是每次 read 的超时；这里只防连接永久挂起，取消仍要等当前 read 返回。
const STREAM_BODY_TIMEOUT: Duration = Duration::from_secs(6 * 3600);

// 进度条刻度：下载占 2%~70%，转写 74%，总结 88%，最后才到 100%。
// 转写 / 总结没有可量化的字节进度，只给阶段锚点；下载内部再按字节线性插值，
// 未知总量时由 `indeterminate` 保持不确定动画，不拿当前字节冒充总量。
const PROGRESS_PREPARE: f32 = 0.5;
const PROGRESS_TOOL_YTDLP: f32 = 0.8;
const PROGRESS_TOOL_FFMPEG: f32 = 1.2;
const PROGRESS_METADATA: f32 = 1.5;
const PROGRESS_DOWNLOAD_START: f32 = 2.0;
const PROGRESS_AUDIO_EXTRACT: f32 = 60.0;
const PROGRESS_DOWNLOAD_END: f32 = 70.0;
const PROGRESS_TRANSCRIBE: f32 = 74.0;
const PROGRESS_SUMMARIZE: f32 = 88.0;
const PROGRESS_FINISHED: f32 = 100.0;

/// 下载选项，顺序与界面下拉菜单一致。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DownloadAction {
    VideoOnly,
    AudioOnly,
    AudioWithSummary,
    VideoWithSummary,
}

impl DownloadAction {
    pub const LABELS: [&'static str; 4] = [
        "仅完整下载",
        "仅下载音频",
        "下载音频并总结",
        "完整下载并总结",
    ];

    /// 默认落在「下载音频并总结」。
    pub const DEFAULT_INDEX: usize = 2;

    pub fn from_index(index: usize) -> Self {
        match index {
            0 => Self::VideoOnly,
            1 => Self::AudioOnly,
            3 => Self::VideoWithSummary,
            _ => Self::AudioWithSummary,
        }
    }

    pub fn wants_video(self) -> bool {
        matches!(self, Self::VideoOnly | Self::VideoWithSummary)
    }

    pub fn wants_audio(self) -> bool {
        matches!(
            self,
            Self::AudioOnly | Self::AudioWithSummary | Self::VideoWithSummary
        )
    }

    pub fn wants_transcript(self) -> bool {
        matches!(self, Self::AudioWithSummary | Self::VideoWithSummary)
    }

    pub fn wants_summary(self) -> bool {
        matches!(self, Self::AudioWithSummary | Self::VideoWithSummary)
    }
}

/// 在线字幕策略，顺序与界面下拉菜单一致。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SubtitleMode {
    #[default]
    Ignore,
    DownloadOnly,
    UseForTranscript,
}

impl SubtitleMode {
    pub const LABELS: [&'static str; 3] = ["忽略", "仅下载字幕", "下载字幕并代替转写"];
    pub const DEFAULT_INDEX: usize = 0;

    pub fn from_index(index: usize) -> Self {
        match index {
            1 => Self::DownloadOnly,
            2 => Self::UseForTranscript,
            _ => Self::Ignore,
        }
    }

    pub fn wants_subtitle(self) -> bool {
        !matches!(self, Self::Ignore)
    }

    pub fn uses_for_transcript(self) -> bool {
        matches!(self, Self::UseForTranscript)
    }
}

/// 一条可用的在线字幕。B 站直接把字幕正文放在元数据里，其他站点通常给 URL。
#[derive(Clone, Debug)]
pub struct SubtitleChoice {
    pub language: String,
    pub extension: String,
    pub name: Option<String>,
    pub automatic: bool,
    pub data: Option<String>,
    pub url: Option<String>,
}

impl SubtitleChoice {
    pub fn label(&self) -> String {
        let mut parts = vec![self.extension.to_ascii_uppercase()];
        parts.push(if self.automatic {
            "自动字幕".to_string()
        } else {
            "人工字幕".to_string()
        });
        let detail = parts.join(", ");
        match self.name.as_deref().filter(|name| !name.is_empty()) {
            Some(name) if name != self.language => {
                format!("{} - {} ({detail})", self.language, name)
            }
            _ => format!("{} ({detail})", self.language),
        }
    }
}

/// 前置检测的结果：视频标题与可供选择的字幕。
#[derive(Clone, Debug)]
pub struct SubtitleDetection {
    pub title: String,
    pub choices: Vec<SubtitleChoice>,
}

/// 前置检测的请求；检测只跑 yt-dlp，不创建下载任务。
#[derive(Clone)]
pub struct SubtitleDetectRequest {
    pub url: String,
    pub cookies: Option<PathBuf>,
    pub bin_dir: PathBuf,
    pub ytdlp: Option<PathBuf>,
    pub node: Option<PathBuf>,
    pub preferred_language: String,
}

/// 下载画质：只影响视频流，音频仍取最佳。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum DownloadQuality {
    #[default]
    Best,
    High,
    Medium,
    Low,
}

impl DownloadQuality {
    /// 选项顺序与界面下拉菜单一致。
    pub const LABELS: [&'static str; 4] = ["最佳画质", "1080p", "720p", "480p"];

    pub fn from_index(index: usize) -> Self {
        match index {
            1 => Self::High,
            2 => Self::Medium,
            3 => Self::Low,
            _ => Self::Best,
        }
    }

    pub fn video_quality(self) -> VideoQuality {
        match self {
            Self::Best => VideoQuality::Best,
            Self::High => VideoQuality::High,
            Self::Medium => VideoQuality::Medium,
            Self::Low => VideoQuality::Low,
        }
    }
}

/// 任务的当前阶段；界面据此决定进度条是定值还是「不确定」动画。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Phase {
    /// 还没有任务。
    #[default]
    Idle,
    Preparing,
    Fetching,
    Downloading,
    Transcribing,
    Summarizing,
    Finished,
    Failed,
}

impl Phase {
    /// 转写与总结没有可量化的字节进度，进度条改为不确定动画。
    pub fn is_indeterminate(self) -> bool {
        matches!(self, Self::Transcribing | Self::Summarizing)
    }

    pub fn is_busy(self) -> bool {
        !matches!(self, Self::Idle | Self::Finished | Self::Failed)
    }
}

/// 一条下载记录：标题、时间与四个文件的落点。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub id: u64,
    pub title: String,
    pub url: String,
    /// 当初下载用的 cookies.txt；重新下载视频 / 音频时照旧带上。
    /// 老记录里没有这一项，缺省即「不带」。
    #[serde(default)]
    pub cookies: Option<String>,
    pub folder: PathBuf,
    /// 形如 `2025-10-17 20:31`。
    pub downloaded_at: String,
    pub video: Option<PathBuf>,
    pub audio: Option<PathBuf>,
    pub transcript: Option<PathBuf>,
    pub summary: Option<PathBuf>,
    /// 四个文件当前是否存在的缓存：重绘与排序不再逐格 `is_file()`。
    ///
    /// 只在载入、任务收尾与记录变更时刷新；程序外删 / 加文件不实时反映。
    #[serde(skip)]
    pub(crate) present: [bool; 4],
}

impl DownloadRecord {
    fn new(url: &str) -> Self {
        Self {
            id: next_record_id(),
            title: String::new(),
            url: url.to_string(),
            cookies: None,
            folder: PathBuf::new(),
            downloaded_at: chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
            video: None,
            audio: None,
            transcript: None,
            summary: None,
            present: [false; 4],
        }
    }

    /// 四个文件里存在任意一个，才算一次有效的下载。
    pub fn has_files(&self) -> bool {
        self.video.is_some()
            || self.audio.is_some()
            || self.transcript.is_some()
            || self.summary.is_some()
    }

    /// 丢掉指向不存在文件的字段，让记录只描述磁盘上真实存在的产物。
    ///
    /// 任务失败时最容易出现「字段写进去了、文件却没写成」：例如下载失败前已经填了
    /// 目录、转写失败时旧指针被截断。收尾时按 `is_file` 统一核一遍，界面上的「存在」
    /// 才可信，补下也只会针对真正缺失的那一步。
    fn prune_missing_files(&mut self) {
        for slot in [
            &mut self.video,
            &mut self.audio,
            &mut self.transcript,
            &mut self.summary,
        ] {
            if slot.as_ref().is_some_and(|path| !path.is_file()) {
                *slot = None;
            }
        }
        self.refresh_presence();
    }

    /// 重算四个文件的存在性缓存。
    pub(crate) fn refresh_presence(&mut self) {
        self.present = [
            self.video.as_ref().is_some_and(|path| path.is_file()),
            self.audio.as_ref().is_some_and(|path| path.is_file()),
            self.transcript.as_ref().is_some_and(|path| path.is_file()),
            self.summary.as_ref().is_some_and(|path| path.is_file()),
        ];
    }
}

/// 任务类型：一次完整下载，或对已有记录补做某一步。
#[derive(Clone)]
pub enum JobTask {
    Download {
        url: String,
        cookies: Option<PathBuf>,
        action: DownloadAction,
        quality: DownloadQuality,
        subtitle_mode: SubtitleMode,
        subtitle: Option<SubtitleChoice>,
    },
    /// 只重跑转写，适用于转写文件缺失的记录。
    Retranscribe { record: DownloadRecord },
    /// 只重跑总结；转写也缺失时先补转写。
    Resummarize { record: DownloadRecord },
    /// 只重新下载视频，写回记录原来的目录；音频流只当合成输入，用完就删。
    RedownloadVideo { record: DownloadRecord },
    /// 只重新下载音频，写回记录原来的目录。
    RedownloadAudio { record: DownloadRecord },
}

/// 重新下载的两种目标。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RedownloadKind {
    Video,
    Audio,
}

/// 一次任务的请求：界面在下手时把所有参数拍成一份，之后不再读界面状态。
pub struct JobRequest {
    pub task: JobTask,
    pub downloads_dir: PathBuf,
    pub bin_dir: PathBuf,
    /// 设置里解析出来的 FFmpeg / yt-dlp；两个都为 `None` 时才去下载。
    pub ffmpeg: Option<PathBuf>,
    pub ffprobe: Option<PathBuf>,
    pub ytdlp: Option<PathBuf>,
    /// 设置里解析出来的 Node.js；有就通过 `--js-runtimes` 交给 yt-dlp。
    pub node: Option<PathBuf>,
    pub whisper_exe: PathBuf,
    pub whisper: WhisperConfig,
    pub ai: AiConfig,
    pub whisper_service: Arc<WhisperService>,
}

/// 界面轮询的共享状态。
#[derive(Default)]
pub struct JobState {
    pub phase: Phase,
    pub progress: f32,
    pub detail: String,
    /// 当前阶段没有可信总量：进度条走不确定动画。
    pub indeterminate: bool,
    pub result: Option<JobOutcome>,
    /// 有变化就 bump；UI 侧 await 这个信号，不再定时轮询。
    pub signal: ProgressSignal,
}

/// 任务结束时的产出：记录、总结预览与错误各一份，互不排斥。
pub struct JobOutcome {
    /// 一个文件都没落下时为 `None`，此时不新增也不更新记录。
    pub record: Option<DownloadRecord>,
    pub summary: Option<String>,
    pub error: Option<String>,
    /// 用户点了「终止」：界面已经收掉进度条，不必再改状态文案。
    pub cancelled: bool,
}

/// 取消开关。下载在等待完成的循环里每 200 毫秒看一次，其余阶段在边界上看。
#[derive(Default)]
pub struct JobControl {
    cancelled: AtomicBool,
}

impl JobControl {
    pub fn new() -> Self {
        Self::default()
    }

    /// 界面点「终止」时调用；任务会在下一个检查点收尾。
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

/// 任务在阶段边界上提前收尾的信号。
#[derive(Debug)]
enum RunError {
    Cancelled,
    Failed(String),
}

impl From<String> for RunError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

/// 界面侧的一次下载会话：谁在跑、用户是否点了终止、结果只收一次。
///
/// 纯状态机，不碰 GPUI 控件；页面只把 [`JobSession::poll`] 的返回值映射成画面。
#[derive(Default)]
pub struct JobSession {
    core: SessionCore,
}

/// 一次轮询快照该怎样处理。
pub enum PollAction {
    /// 旧任务的迟到快照，直接丢弃。
    Ignore,
    /// 用户点了终止，后台还在收尾；继续轮询等结果。
    WaitForResult,
    /// 任务仍在进行。
    Continue,
    /// 收到结果，会话已结束；`cancelled` 表示用户点过终止。
    Finish {
        outcome: Box<JobOutcome>,
        cancelled: bool,
    },
}

impl JobSession {
    /// 开始一次新任务：分配新编号并清掉上一次的终止标记。
    pub fn start(&mut self) -> u64 {
        self.core.start()
    }

    pub fn active(&self) -> Option<u64> {
        self.core.active()
    }

    pub fn cancel_requested(&self) -> bool {
        self.core.is_terminating()
    }

    /// 点「终止」：已经在终止中或没有任务时返回 `false`。
    pub fn request_cancel(&mut self) -> bool {
        self.core.request_cancel()
    }

    /// 收一次轮询结果；旧编号与结束后的重复轮询都返回 [`PollAction::Ignore`]。
    pub fn poll(&mut self, id: u64, result: Option<JobOutcome>) -> PollAction {
        if self.core.active() != Some(id) {
            return PollAction::Ignore;
        }
        if self.core.is_terminating() && result.is_none() {
            return PollAction::WaitForResult;
        }
        match result {
            Some(outcome) => {
                let cancelled = self.core.is_terminating();
                self.core.finish();
                PollAction::Finish {
                    outcome: Box::new(outcome),
                    cancelled,
                }
            }
            None => PollAction::Continue,
        }
    }

    /// 收尾兜底：任务号与终止标记一起清掉；重复调用无副作用。
    pub fn finish(&mut self) {
        self.core.finish();
    }
}

/// 起一个后台线程跑完整任务；返回后由界面轮询 [`JobState`]。
pub fn spawn_job(request: JobRequest, state: Arc<Mutex<JobState>>, control: Arc<JobControl>) {
    let label = describe_task(&request.task);
    crate::logger::info(format!("任务开始：{label}"));
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build();
        let result = match runtime {
            // 任务里一处 panic 不该让界面一直停在「下载中」。
            Ok(runtime) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                runtime.block_on(execute(request, &state, &control))
            }))
            .unwrap_or_else(|payload| {
                // hook 已经记下位置与 backtrace，这里把 catch 到的 payload 再补一条。
                let reason = crate::logger::panic_payload(&*payload);
                crate::logger::error(format!("下载线程异常退出：{reason}"));
                JobOutcome {
                    record: None,
                    summary: None,
                    error: Some(redact_text(&format!("下载线程异常退出：{reason}"))),
                    cancelled: false,
                }
            }),
            Err(error) => JobOutcome {
                record: None,
                summary: None,
                error: Some(redact_text(&format!("无法创建下载运行时：{error}"))),
                cancelled: false,
            },
        };
        if result.cancelled {
            crate::logger::warn(format!("任务已终止：{label}"));
        } else if let Some(error) = &result.error {
            crate::logger::error(format!("任务失败：{label} · {error}"));
        } else {
            crate::logger::info(format!("任务完成：{label}"));
        }
        {
            let mut guard = state.lock_recovered();
            if result.cancelled {
                guard.phase = Phase::Idle;
            } else if result.error.is_some() {
                guard.phase = Phase::Failed;
            } else {
                guard.progress = PROGRESS_FINISHED;
                guard.phase = Phase::Finished;
            }
            guard.indeterminate = false;
            guard.result = Some(result);
            guard.signal.bump();
        }
    });
}

/// 日志里给任务起的一个能检索的名字。
fn describe_task(task: &JobTask) -> String {
    match task {
        JobTask::Download { url, action, .. } => {
            format!("下载 ({action:?}) {}", redact_urls(url))
        }
        JobTask::Retranscribe { record } => format!("重新转写 {}", record.title),
        JobTask::Resummarize { record } => format!("重新总结 {}", record.title),
        JobTask::RedownloadVideo { record } => {
            format!(
                "重新下载视频 {} ({})",
                record.title,
                redact_urls(&record.url)
            )
        }
        JobTask::RedownloadAudio { record } => {
            format!(
                "重新下载音频 {} ({})",
                record.title,
                redact_urls(&record.url)
            )
        }
    }
}

async fn execute(
    request: JobRequest,
    state: &Arc<Mutex<JobState>>,
    control: &Arc<JobControl>,
) -> JobOutcome {
    let mut record = match &request.task {
        JobTask::Download { url, .. } => DownloadRecord::new(url),
        JobTask::Retranscribe { record }
        | JobTask::Resummarize { record }
        | JobTask::RedownloadVideo { record }
        | JobTask::RedownloadAudio { record } => record.clone(),
    };

    let result = run(&request, state, control, &mut record).await;
    // 记录只描述真实落盘的文件：失败留下的空指针、被删掉的旧文件都在这里清掉。
    record.prune_missing_files();
    match result {
        Ok(summary) => JobOutcome {
            record: record.has_files().then_some(record),
            summary,
            error: None,
            cancelled: false,
        },
        Err(RunError::Cancelled) => JobOutcome {
            record: record.has_files().then_some(record),
            summary: None,
            error: None,
            cancelled: true,
        },
        Err(RunError::Failed(error)) => JobOutcome {
            record: record.has_files().then_some(record),
            summary: None,
            // 所有失败文案在这里统一脱敏：yt-dlp / ffmpeg / AI 网关的报错里都可能
            // 带着签名链接或密钥，状态栏与日志都不能原样出现。
            error: Some(redact_text(&error)),
            cancelled: false,
        },
    }
}

/// 补做任务只往记录里的目录写：目录为空或跑出下载根目录都直接拒绝。
///
/// `folder` 来自 downloads.json，损坏或手改后可能是空串 / 别的目录；空串会让产物
/// 落到当前工作目录 (exe 旁边)，跑出根目录则可能覆盖用户别处的文件。
fn ensure_record_folder(record: &DownloadRecord, downloads_dir: &Path) -> Result<(), RunError> {
    if record.folder.as_os_str().is_empty() {
        return Err(RunError::Failed(
            "记录里没有保存目录，无法补做；请重新下载".to_string(),
        ));
    }
    if !path_within(downloads_dir, &record.folder) {
        return Err(RunError::Failed(format!(
            "记录的保存目录不在下载目录内：{}",
            record.folder.display()
        )));
    }
    Ok(())
}

/// `path` 是否就是 `root` 或位于其下 (大小写不敏感，Windows 口径)。
fn path_within(root: &Path, path: &Path) -> bool {
    let absolute =
        |value: &Path| std::path::absolute(value).unwrap_or_else(|_| value.to_path_buf());
    let key = |value: &Path| value.to_string_lossy().to_lowercase().replace('/', "\\");
    let root = key(&absolute(root));
    let path = key(&absolute(path));
    path == root || path.starts_with(&(root + "\\"))
}

async fn run(
    request: &JobRequest,
    state: &Arc<Mutex<JobState>>,
    control: &Arc<JobControl>,
    record: &mut DownloadRecord,
) -> Result<Option<String>, RunError> {
    match &request.task {
        JobTask::Download {
            url,
            cookies,
            action,
            quality,
            subtitle_mode,
            subtitle,
        } => {
            run_download(
                request,
                url,
                cookies.as_deref(),
                *action,
                *quality,
                *subtitle_mode,
                subtitle.as_ref(),
                state,
                control,
                record,
            )
            .await
        }
        JobTask::Retranscribe { .. } => {
            ensure_record_folder(record, &request.downloads_dir)?;
            let audio = audio_of(record)?;
            let folder = record.folder.clone();
            let transcription =
                transcribe(request, &audio, state, control, DEFAULT_TRANSCRIBE_BUDGET).await?;
            write_transcript(&folder, record, &transcription).await?;
            Ok(None)
        }
        JobTask::Resummarize { .. } => {
            ensure_record_folder(record, &request.downloads_dir)?;
            let folder = record.folder.clone();
            let mut transcription = match record.transcript.as_ref().filter(|path| path.is_file()) {
                Some(path) => {
                    let text = tokio::fs::read_to_string(path)
                        .await
                        .map_err(|error| RunError::Failed(format!("读取转写结果失败：{error}")))?;
                    let segments = load_timeline(&folder).await.unwrap_or_default();
                    Transcription { text, segments }
                }
                None => {
                    let audio = audio_of(record)?;
                    let transcription =
                        transcribe(request, &audio, state, control, DEFAULT_TRANSCRIBE_BUDGET)
                            .await?;
                    write_transcript(&folder, record, &transcription).await?;
                    transcription
                }
            };
            let visual_enabled = request
                .ai
                .visual_check
                .enabled(record.video.as_ref().is_some_and(|path| path.is_file()));
            if request.ai.visual_check == VisualCheckMode::Force {
                // 强制启用时缺视频就按记录里的链接补下；完整下载时启用不会主动补视频。
                ensure_visual_video(request, state, control, record).await?;
            }
            if visual_enabled {
                if transcription.segments.is_empty() {
                    // 升级前只写了 transcript.txt：借已有音频补一份带时点的转写。
                    let audio = record.audio.as_ref().filter(|path| path.is_file()).cloned();
                    if let Some(audio) = audio.filter(|_| request.whisper_exe.is_file()) {
                        let fresh =
                            transcribe(request, &audio, state, control, DEFAULT_TRANSCRIBE_BUDGET)
                                .await?;
                        write_transcript(&folder, record, &fresh).await?;
                        transcription = fresh;
                    }
                }
                if transcription.segments.is_empty() {
                    return Err(RunError::Failed(
                        "没有可用的转写时点信息，无法进行视觉校验；请先重新转写，或在设置里关闭视觉校验".to_string(),
                    ));
                }
            }
            let content = summarize(
                request,
                SummaryInput {
                    transcript: &transcription.text,
                    segments: &transcription.segments,
                    video: if visual_enabled {
                        record.video.as_deref()
                    } else {
                        None
                    },
                    visual: visual_enabled,
                },
                state,
                control,
            )
            .await?;
            write_summary(&folder, record, &content).await?;
            Ok(Some(content))
        }
        JobTask::RedownloadVideo { .. } => {
            ensure_record_folder(record, &request.downloads_dir)?;
            redownload(request, RedownloadKind::Video, state, control, record).await?;
            Ok(None)
        }
        JobTask::RedownloadAudio { .. } => {
            ensure_record_folder(record, &request.downloads_dir)?;
            redownload(request, RedownloadKind::Audio, state, control, record).await?;
            Ok(None)
        }
    }
}

/// 视觉校验必须要有视频：老记录缺视频时按记录里的链接补下，写回原目录。
async fn ensure_visual_video(
    request: &JobRequest,
    state: &Arc<Mutex<JobState>>,
    control: &Arc<JobControl>,
    record: &mut DownloadRecord,
) -> Result<(), RunError> {
    if record.video.as_ref().is_some_and(|path| path.is_file()) {
        return Ok(());
    }
    crate::logger::info("视觉校验需要视频，正在按记录补下视频…");
    redownload(request, RedownloadKind::Video, state, control, record).await
}

/// 下载中的临时文件：离开作用域就删，成功改名后自然成为空操作。
///
/// 补下沿用旧目录时，所有新内容都先落到临时名，成功后再原子替换原文件；
/// 中途失败时旧的 video / audio 不会被截断，临时文件也不会留下。
struct TempFile(PathBuf);

impl TempFile {
    fn new(path: PathBuf) -> Self {
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// 补下缺失的视频 / 音频：复用记录里的目录与 cookies，只覆盖对应的那一个文件。
async fn redownload(
    request: &JobRequest,
    kind: RedownloadKind,
    state: &Arc<Mutex<JobState>>,
    control: &Arc<JobControl>,
    record: &mut DownloadRecord,
) -> Result<(), RunError> {
    set_phase(
        state,
        Phase::Preparing,
        PROGRESS_PREPARE,
        "正在准备 yt-dlp 与 ffmpeg…",
    );
    let (ytdlp, ffmpeg) = ensure_binaries(request, state, control).await?;
    check(control)?;

    // cookies 只在文件还在时才带：老记录里的路径可能早被删了。
    let cookies: Option<PathBuf> = record
        .cookies
        .as_deref()
        .map(PathBuf::from)
        .filter(|path| path.is_file());

    let mut builder = Downloader::builder(
        Libraries::new(ytdlp.clone(), ffmpeg.clone()),
        &request.downloads_dir,
    )
    .with_timeout(Duration::from_secs(900));
    if let Some(cookies) = &cookies {
        builder = builder.with_cookies(cookies);
    }
    let downloader = builder
        .build()
        .await
        .map_err(|error| format!("初始化下载器失败：{}", describe(&error)))?;

    // crate 通道的进度靠事件总线：补下也要订阅，否则进度条会冻在 2%。
    let forwarder = tokio::spawn(forward_events(downloader.subscribe_events(), state.clone()));
    let result = redownload_media(
        request,
        kind,
        state,
        control,
        record,
        &ytdlp,
        &ffmpeg,
        &downloader,
        cookies.as_deref(),
    )
    .await;
    forwarder.abort();
    result
}

/// 补下的主体：取元数据、按目标下载并写回记录。
#[allow(clippy::too_many_arguments)]
async fn redownload_media(
    request: &JobRequest,
    kind: RedownloadKind,
    state: &Arc<Mutex<JobState>>,
    control: &Arc<JobControl>,
    record: &mut DownloadRecord,
    ytdlp: &Path,
    ffmpeg: &Path,
    downloader: &Downloader,
    cookies: Option<&Path>,
) -> Result<(), RunError> {
    set_phase(
        state,
        Phase::Fetching,
        PROGRESS_METADATA,
        "正在解析视频信息…",
    );
    let video = fetch_video(ytdlp, &record.url, cookies, request.node.as_deref(), state).await?;
    check(control)?;

    let folder = record.folder.clone();
    tokio::fs::create_dir_all(&folder)
        .await
        .map_err(|error| format!("无法创建目录 {}：{error}", folder.display()))?;

    // 记录里的页面地址决定要不要自带 Referer。
    let progress = StreamProgress::default();
    let target = StreamTarget {
        downloader,
        state,
        control,
        progress: &progress,
        referer: stream_referer(&record.url),
    };

    match kind {
        RedownloadKind::Video => {
            set_phase(
                state,
                Phase::Downloading,
                PROGRESS_DOWNLOAD_START,
                "正在下载视频…",
            );
            match video.select_video_format(VideoQuality::Best, VideoCodecPreference::Any) {
                Some(format) => {
                    // 中间流与合成结果都用临时名：失败时旧 video.mp4 原样保留。
                    let stream = TempFile::new(folder.join(format!(
                        "video_stream.{}",
                        format.download_info.ext.as_str()
                    )));
                    download_stream(&target, format, stream.path()).await?;

                    let audio_format = video
                        .select_audio_format(AudioQuality::Best, AudioCodecPreference::Any)
                        .ok_or_else(|| RunError::Failed("该视频没有可用的纯音频流".to_string()))?;
                    let audio_stream = TempFile::new(folder.join(format!(
                        "audio_stream.{}",
                        audio_format.download_info.ext.as_str()
                    )));
                    download_stream(&target, audio_format, audio_stream.path()).await?;
                    check(control)?;

                    set_phase(
                        state,
                        Phase::Downloading,
                        PROGRESS_DOWNLOAD_END,
                        "正在合成视频…",
                    );
                    let merged = TempFile::new(folder.join("video.download.mp4"));
                    let output = folder.join("video.mp4");
                    let produced = downloader
                        .combine_audio_and_video_to_path(
                            audio_stream.path(),
                            stream.path(),
                            merged.path(),
                        )
                        .await
                        .map_err(|error| format!("合成视频失败：{}", describe(&error)))?;
                    if !produced.is_file() {
                        return Err(RunError::Failed(format!(
                            "合成后的视频不存在：{}",
                            produced.display()
                        )));
                    }
                    // 全部成功才用新文件原子替换旧视频。
                    tokio::fs::rename(&produced, &output)
                        .await
                        .map_err(|error| format!("替换视频失败：{error}"))?;
                    replace_old_video(record, &output).await;
                }
                None => {
                    // 只剩音视频合流格式时它自带音频，下下来就是成品。
                    let format = muxed_format(&video)
                        .ok_or_else(|| RunError::Failed("该视频没有可用的视频流".to_string()))?;
                    let temp = TempFile::new(folder.join(format!(
                        "video.download.{}",
                        format.download_info.ext.as_str()
                    )));
                    download_stream(&target, format, temp.path()).await?;
                    let output =
                        folder.join(format!("video.{}", format.download_info.ext.as_str()));
                    tokio::fs::rename(temp.path(), &output)
                        .await
                        .map_err(|error| format!("替换视频失败：{error}"))?;
                    replace_old_video(record, &output).await;
                }
            }
        }
        RedownloadKind::Audio => {
            set_phase(
                state,
                Phase::Downloading,
                PROGRESS_DOWNLOAD_START,
                "正在下载音频…",
            );
            let path = match video
                .select_audio_format(AudioQuality::Best, AudioCodecPreference::Any)
            {
                Some(format) => {
                    let temp = TempFile::new(folder.join(format!(
                        "audio.download.{}",
                        format.download_info.ext.as_str()
                    )));
                    download_stream(&target, format, temp.path()).await?;
                    let output =
                        folder.join(format!("audio.{}", format.download_info.ext.as_str()));
                    tokio::fs::rename(temp.path(), &output)
                        .await
                        .map_err(|error| format!("替换音频失败：{error}"))?;
                    output
                }
                None => {
                    set_phase(
                        state,
                        Phase::Downloading,
                        PROGRESS_DOWNLOAD_START,
                        "正在下载合流文件…",
                    );
                    let format = muxed_format(&video)
                        .ok_or_else(|| RunError::Failed("该视频没有可用的纯音频流".to_string()))?;
                    let muxed = TempFile::new(
                        folder.join(format!("muxed.{}", format.download_info.ext.as_str())),
                    );
                    download_stream(&target, format, muxed.path()).await?;
                    set_phase(
                        state,
                        Phase::Downloading,
                        PROGRESS_AUDIO_EXTRACT,
                        "正在提取音频…",
                    );
                    let audio_temp = TempFile::new(folder.join("audio.download.m4a"));
                    extract_audio(ffmpeg, muxed.path(), audio_temp.path()).await?;
                    let output = folder.join("audio.m4a");
                    tokio::fs::rename(audio_temp.path(), &output)
                        .await
                        .map_err(|error| format!("替换音频失败：{error}"))?;
                    output
                }
            };
            // 换了容器扩展名时把旧的音频删掉，别在同一目录留下两份。
            if let Some(old) = record.audio.take()
                && old != path
            {
                let _ = tokio::fs::remove_file(&old).await;
            }
            record.audio = Some(path);
        }
    }

    set_phase(state, Phase::Finished, PROGRESS_FINISHED, "完成");
    Ok(())
}

/// 覆盖记录里的旧视频：换了容器扩展名时把旧文件删掉，别在同一目录留两份。
async fn replace_old_video(record: &mut DownloadRecord, path: &Path) {
    if let Some(old) = record.video.take()
        && old != path
    {
        let _ = tokio::fs::remove_file(&old).await;
    }
    record.video = Some(path.to_path_buf());
}

/// 转写预算：至少 15 分钟；按视频时长的 2 倍放宽，封顶 6 小时。
///
/// 900 秒对两小时以上的长视频不够用，但也不该让一个坏请求永远挂着。
fn transcription_budget(duration: Option<i64>) -> Duration {
    let doubled = duration.unwrap_or(0).max(0) as u64 * 2;
    Duration::from_secs(doubled.clamp(
        DEFAULT_TRANSCRIBE_BUDGET.as_secs(),
        MAX_TRANSCRIBE_BUDGET.as_secs(),
    ))
}

fn audio_of(record: &DownloadRecord) -> Result<PathBuf, RunError> {
    record
        .audio
        .as_ref()
        .filter(|path| path.is_file())
        .cloned()
        .ok_or_else(|| RunError::Failed("该记录里没有可用的音频文件".to_string()))
}

/// 强制启用视觉校验时，「下载音频并总结」也要拿到视频，按「完整下载并总结」处理。
/// 另外两种模式 (关闭 / 完整下载时启用) 不改用户选的下载内容。
fn effective_download_action(mode: VisualCheckMode, action: DownloadAction) -> DownloadAction {
    if mode == VisualCheckMode::Force && action == DownloadAction::AudioWithSummary {
        DownloadAction::VideoWithSummary
    } else {
        action
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_download(
    request: &JobRequest,
    url: &str,
    cookies: Option<&Path>,
    action: DownloadAction,
    quality: DownloadQuality,
    subtitle_mode: SubtitleMode,
    subtitle: Option<&SubtitleChoice>,
    state: &Arc<Mutex<JobState>>,
    control: &Arc<JobControl>,
    record: &mut DownloadRecord,
) -> Result<Option<String>, RunError> {
    // 强制视觉校验要抽帧：默认的「下载音频并总结」没有视频，按「完整下载并总结」处理。
    // 「完整下载时启用」不改下载内容，音频任务没有视频就不启用视觉校验。
    let original_action = action;
    let action = effective_download_action(request.ai.visual_check, action);
    if action != original_action {
        crate::logger::info("视觉校验为强制启用：下载音频并总结时额外下载并保留视频");
    }
    // 记下这次用的 cookies：以后补下视频 / 音频时不必再问用户。
    record.cookies = cookies.map(|path| path.display().to_string());
    set_phase(
        state,
        Phase::Preparing,
        PROGRESS_PREPARE,
        "正在准备 yt-dlp 与 ffmpeg…",
    );
    let (ytdlp, ffmpeg) = ensure_binaries(request, state, control).await?;
    check(control)?;

    let mut builder = Downloader::builder(
        Libraries::new(ytdlp.clone(), ffmpeg.clone()),
        &request.downloads_dir,
    )
    // yt-dlp 取元数据与 ffmpeg 合流都受这个超时管；长视频给到 15 分钟。
    .with_timeout(Duration::from_secs(900));
    if let Some(cookies) = cookies {
        builder = builder.with_cookies(cookies);
    }
    let downloader = builder
        .build()
        .await
        .map_err(|error| format!("初始化下载器失败：{}", describe(&error)))?;

    let forwarder = tokio::spawn(forward_events(downloader.subscribe_events(), state.clone()));

    let result = download_with(
        request,
        url,
        cookies,
        action,
        quality,
        subtitle_mode,
        subtitle,
        &downloader,
        &ytdlp,
        &ffmpeg,
        state,
        control,
        record,
    )
    .await;
    // 失败 / 取消后的收尾：目录是 unique_folder 新建的，里面没进记录的都是中间件。
    if result.is_err() {
        cleanup_partial_download(record);
    }
    forwarder.abort();
    result
}

#[allow(clippy::too_many_arguments)]
async fn download_with(
    request: &JobRequest,
    url: &str,
    cookies: Option<&Path>,
    action: DownloadAction,
    quality: DownloadQuality,
    subtitle_mode: SubtitleMode,
    subtitle: Option<&SubtitleChoice>,
    downloader: &Downloader,
    ytdlp: &Path,
    ffmpeg: &Path,
    state: &Arc<Mutex<JobState>>,
    control: &Arc<JobControl>,
    record: &mut DownloadRecord,
) -> Result<Option<String>, RunError> {
    set_phase(
        state,
        Phase::Fetching,
        PROGRESS_METADATA,
        "正在解析视频信息…",
    );
    let video = fetch_video(ytdlp, url, cookies, request.node.as_deref(), state).await?;
    check(control)?;

    record.title = clean_title(&video.title, &video.id);
    let folder = unique_folder(&request.downloads_dir, &record.title);
    tokio::fs::create_dir_all(&folder)
        .await
        .map_err(|error| format!("无法创建目录 {}：{error}", folder.display()))?;
    record.folder = folder.clone();

    set_phase(
        state,
        Phase::Downloading,
        PROGRESS_DOWNLOAD_START,
        "正在下载…",
    );

    // B 站的流要自带 Referer，其余站点仍走 crate 下载器；进度按同一套算法累加。
    let progress = StreamProgress::default();
    let target = StreamTarget {
        downloader,
        state,
        control,
        progress: &progress,
        referer: stream_referer(url),
    };

    // 各自下成独立的流文件：纯视频与纯音频分开抓，再交给 ffmpeg 合成。
    // 不用 `DownloadBuilder::execute`：它并发抓两路，B 站的 CDN 上有一路会以
    // 「error decoding response body」告终，而同样的流单独抓是稳定的。
    // 单独的视频流 / 音频流都可能没有：YouTube 的 SABR 实验下只剩音视频合流格式。
    let mut video_stream = None;
    let mut muxed_video = None;
    if action.wants_video() {
        match video.select_video_format(quality.video_quality(), VideoCodecPreference::Any) {
            Some(format) => {
                // 中间流单独起名：合成输出是 video.mp4，不能与输入同名。
                let path = folder.join(format!(
                    "video_stream.{}",
                    format.download_info.ext.as_str()
                ));
                download_stream(&target, format, &path).await?;
                video_stream = Some(path);
            }
            None => {
                let format = muxed_format(&video)
                    .ok_or_else(|| RunError::Failed("该视频没有可用的视频流".to_string()))?;
                let path = folder.join(format!("video.{}", format.download_info.ext.as_str()));
                download_stream(&target, format, &path).await?;
                // 合流文件自带音频，下完就是完整成品：立刻写进记录，后面抽音频失败 /
                // 取消时 `cleanup_partial_download` 才不会把它当中间件删掉。
                record.video = Some(path.clone());
                muxed_video = Some(path);
            }
        }
    }

    let mut audio_path = None;
    // 只要出完整视频，就一定要先有音频流才能合成。
    if action.wants_video() || action.wants_audio() {
        match video.select_audio_format(AudioQuality::Best, AudioCodecPreference::Any) {
            Some(format) => {
                let path = folder.join(format!("audio.{}", format.download_info.ext.as_str()));
                download_stream(&target, format, &path).await?;
                audio_path = Some(path);
            }
            None => {
                // 合流文件里带音频，抽出来即可；纯音频任务才需要再下一份。
                let muxed = match &muxed_video {
                    Some(path) => path.clone(),
                    None => {
                        let format = muxed_format(&video).ok_or_else(|| {
                            RunError::Failed("该视频没有可用的纯音频流".to_string())
                        })?;
                        let temp =
                            folder.join(format!("muxed.{}", format.download_info.ext.as_str()));
                        download_stream(&target, format, &temp).await?;
                        temp
                    }
                };
                set_phase(
                    state,
                    Phase::Downloading,
                    PROGRESS_AUDIO_EXTRACT,
                    "正在提取音频…",
                );
                let audio = folder.join("audio.m4a");
                extract_audio(ffmpeg, &muxed, &audio).await?;
                if muxed_video.is_none() {
                    let _ = tokio::fs::remove_file(&muxed).await;
                }
                audio_path = Some(audio);
            }
        }
    }
    // 音频落到最终文件名就算完成：先入账，再去做可能失败的合流。
    record.audio = audio_path.clone();
    check(control)?;

    if let Some(stream) = video_stream {
        let audio = audio_path
            .as_ref()
            .ok_or_else(|| RunError::Failed("缺少音频流，无法合成视频".to_string()))?;
        set_phase(
            state,
            Phase::Downloading,
            PROGRESS_DOWNLOAD_END,
            "正在合成视频…",
        );
        let output = folder.join("video.mp4");
        let merged = downloader
            .combine_audio_and_video_to_path(audio, &stream, &output)
            .await
            .map_err(|error| format!("合成视频失败：{}", describe(&error)))?;
        if !merged.is_file() {
            return Err(RunError::Failed(format!(
                "合成后的视频不存在：{}",
                merged.display()
            )));
        }
        let _ = tokio::fs::remove_file(&stream).await;
        record.video = Some(merged);
        // 只是完整下载时，音频只是合成用的中间件，不留也不记录。
        if !action.wants_audio() {
            let _ = tokio::fs::remove_file(audio).await;
            audio_path = None;
            record.audio = None;
        }
    } else if let Some(path) = muxed_video {
        // 合流文件自带音频，直接就是成品。
        record.video = Some(path);
        if !action.wants_audio() {
            if let Some(audio) = audio_path.take() {
                let _ = tokio::fs::remove_file(&audio).await;
            }
            record.audio = None;
        }
    }
    check(control)?;

    let subtitle = if subtitle_mode.wants_subtitle() {
        match subtitle {
            Some(choice) => prepare_subtitle(&folder, choice, state, control).await?,
            None => None,
        }
    } else {
        None
    };
    check(control)?;

    let mut transcript: Option<Transcription> = None;
    if action.wants_transcript() {
        let transcription = match (subtitle_mode.uses_for_transcript(), subtitle) {
            (true, Some(prepared)) if !prepared.text.trim().is_empty() => {
                crate::logger::info("使用在线字幕代替 Whisper 转写");
                Transcription {
                    text: prepared.text,
                    segments: prepared.segments,
                }
            }
            _ => {
                let audio = audio_path
                    .ok_or_else(|| RunError::Failed("没有音频文件可供转写".to_string()))?;
                transcribe(
                    request,
                    &audio,
                    state,
                    control,
                    transcription_budget(video.duration),
                )
                .await?
            }
        };
        write_transcript(&folder, record, &transcription).await?;
        transcript = Some(transcription);
    }

    let summary = if action.wants_summary() {
        let transcription =
            transcript.ok_or_else(|| RunError::Failed("没有转写文字可供总结".to_string()))?;
        let visual_enabled = request.ai.visual_check.enabled(action.wants_video());
        if visual_enabled && transcription.segments.is_empty() {
            return Err(RunError::Failed(
                "转写结果没有时点信息，无法进行视觉校验；请把设置里的「视觉校验」设为关闭后重试"
                    .to_string(),
            ));
        }
        let video_path = if visual_enabled {
            Some(
                record
                    .video
                    .as_ref()
                    .filter(|path| path.is_file())
                    .cloned()
                    .ok_or_else(|| {
                        RunError::Failed("视觉校验需要视频文件，但本次没有下载到视频".to_string())
                    })?,
            )
        } else {
            None
        };
        let content = summarize(
            request,
            SummaryInput {
                transcript: &transcription.text,
                segments: &transcription.segments,
                video: video_path.as_deref(),
                visual: visual_enabled,
            },
            state,
            control,
        )
        .await?;
        write_summary(&folder, record, &content).await?;
        Some(content)
    } else {
        None
    };

    set_phase(state, Phase::Finished, PROGRESS_FINISHED, "完成");
    Ok(summary)
}

fn check(control: &JobControl) -> Result<(), RunError> {
    if control.is_cancelled() {
        Err(RunError::Cancelled)
    } else {
        Ok(())
    }
}

/// 转写一步：起 Whisper 服务并等它出文本与带时点的分段。
///
/// 服务启动阶段会响应取消；HTTP POST 一旦发出去就只能在 `TRANSCRIBE_TIMEOUT`
/// 或服务返回后收尾，回来后由调用方检查一次取消。
async fn transcribe(
    request: &JobRequest,
    audio: &Path,
    state: &Arc<Mutex<JobState>>,
    control: &Arc<JobControl>,
    budget: Duration,
) -> Result<Transcription, RunError> {
    check(control)?;
    set_phase(
        state,
        Phase::Transcribing,
        PROGRESS_TRANSCRIBE,
        "正在转写音频…",
    );

    let service = request.whisper_service.clone();
    let exe = request.whisper_exe.clone();
    let config = request.whisper.clone();
    let audio = audio.to_path_buf();
    let state_for_note = state.clone();
    let control_for_cancel = control.clone();
    let result = tokio::task::spawn_blocking(move || {
        service.transcribe(
            &exe,
            &config,
            &audio,
            &|detail| {
                set_phase(
                    &state_for_note,
                    Phase::Transcribing,
                    PROGRESS_TRANSCRIBE,
                    detail,
                );
            },
            &|| control_for_cancel.is_cancelled(),
            budget,
        )
    })
    .await
    .map_err(|error| RunError::Failed(format!("转写任务异常：{error}")))?;

    match result {
        Ok(transcription) => {
            check(control)?;
            Ok(transcription)
        }
        // Whisper 启动阶段被终止：按取消收尾，不要记成一次失败。
        Err(_) if control.is_cancelled() => Err(RunError::Cancelled),
        Err(error) => Err(RunError::Failed(error)),
    }
}

/// 一次总结需要的输入：纯文本、时点分段与 (视觉校验时的) 视频文件。
struct SummaryInput<'a> {
    transcript: &'a str,
    segments: &'a [Segment],
    video: Option<&'a Path>,
    /// 这次任务是否实际启用视觉校验 (模式 + 当前任务是否有视频共同决定)。
    visual: bool,
}

/// 总结一步：同样不可中断，回来后检查取消，避免把已终止任务的结果落盘。
async fn summarize(
    request: &JobRequest,
    input: SummaryInput<'_>,
    state: &Arc<Mutex<JobState>>,
    control: &Arc<JobControl>,
) -> Result<String, RunError> {
    check(control)?;
    set_phase(
        state,
        Phase::Summarizing,
        PROGRESS_SUMMARIZE,
        "正在生成总结…",
    );

    let config = request.ai.clone();
    let transcript = input.transcript.to_string();
    let segments = input.segments.to_vec();
    let video = input.video.map(Path::to_path_buf);
    let visual = input.visual;
    let ffmpeg = request.ffmpeg.clone().filter(|path| path.is_file());
    let ffprobe = request.ffprobe.clone().filter(|path| path.is_file());
    let state_for_note = state.clone();
    let content = tokio::task::spawn_blocking(move || {
        if visual {
            let video =
                video.ok_or_else(|| "视觉校验需要视频文件，但找不到该记录的视频".to_string())?;
            let ffmpeg = ffmpeg.ok_or_else(|| "未找到 ffmpeg，无法进行视觉校验".to_string())?;
            ai::summarize_with_visual(
                &config,
                &segments,
                &video,
                &ffmpeg,
                ffprobe.as_deref(),
                &|detail| {
                    set_phase(
                        &state_for_note,
                        Phase::Summarizing,
                        PROGRESS_SUMMARIZE,
                        detail,
                    );
                },
            )
        } else {
            ai::summarize(&config, &transcript)
        }
    })
    .await
    .map_err(|error| RunError::Failed(format!("总结任务异常：{error}")))??;

    check(control)?;
    Ok(content)
}

async fn write_transcript(
    folder: &Path,
    record: &mut DownloadRecord,
    transcription: &Transcription,
) -> Result<(), RunError> {
    let path = folder.join("transcript.txt");
    write_text_atomic(&path, &transcription.text).await?;
    record.transcript = Some(path);
    let timed = folder.join(TIMED_TRANSCRIPT_FILE);
    if transcription.segments.is_empty() {
        // 重新转写后如果拿不到分段，旧的时点文件不能再留着误导视觉校验。
        let _ = tokio::fs::remove_file(&timed).await;
    } else {
        let json = transcript::timed_json(&transcription.segments).map_err(RunError::Failed)?;
        write_text_atomic(&timed, &json).await?;
    }
    Ok(())
}

/// 找一份可用的转写时点：优先本次落盘的 `transcript.timed.json`，老记录回退到目录里的
/// 原始在线字幕文件。
async fn load_timeline(folder: &Path) -> Option<Vec<Segment>> {
    let timed = folder.join(TIMED_TRANSCRIPT_FILE);
    if let Ok(text) = tokio::fs::read_to_string(&timed).await
        && let Some(segments) = transcript::parse_timed_json(&text)
    {
        return Some(segments);
    }
    let mut entries = tokio::fs::read_dir(folder).await.ok()?;
    let mut subtitles: Vec<PathBuf> = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name().to_string_lossy().to_string();
        let extension = entry
            .path()
            .extension()
            .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if name.starts_with("subtitle.")
            && matches!(extension.as_str(), "srt" | "vtt" | "ass" | "ssa")
        {
            subtitles.push(entry.path());
        }
    }
    subtitles.sort();
    for path in subtitles {
        let extension = path
            .extension()
            .map(|extension| extension.to_string_lossy().to_string())
            .unwrap_or_default();
        if let Ok(raw) = tokio::fs::read_to_string(&path).await {
            let segments = transcript::parse_subtitle(&raw, &extension);
            if !segments.is_empty() {
                return Some(segments);
            }
        }
    }
    None
}

/// 界面判断「重新总结」是否要拉起 Whisper：记录里已有可用的时点信息时不必再转写。
pub(crate) fn has_timeline(record: &DownloadRecord) -> bool {
    let folder = &record.folder;
    if let Ok(text) = std::fs::read_to_string(folder.join(TIMED_TRANSCRIPT_FILE))
        && transcript::parse_timed_json(&text).is_some()
    {
        return true;
    }
    std::fs::read_dir(folder)
        .map(|entries| {
            entries.flatten().any(|entry| {
                let name = entry.file_name().to_string_lossy().to_string();
                let extension = entry
                    .path()
                    .extension()
                    .map(|extension| extension.to_string_lossy().to_ascii_lowercase())
                    .unwrap_or_default();
                name.starts_with("subtitle.")
                    && matches!(extension.as_str(), "srt" | "vtt" | "ass" | "ssa")
            })
        })
        .unwrap_or(false)
}

async fn write_summary(
    folder: &Path,
    record: &mut DownloadRecord,
    content: &str,
) -> Result<(), RunError> {
    let path = folder.join("summary.md");
    write_text_atomic(&path, content).await?;
    record.summary = Some(path);
    Ok(())
}

/// 先写同目录的临时文件，再原子替换，避免写一半把上一版转写 / 总结毁掉。
///
/// 失败时临时文件不会留下；目标文件保持原样，记录里的指针也就仍然有效。
async fn write_text_atomic(path: &Path, text: &str) -> Result<(), RunError> {
    let temp = temp_path(path, "tmp");
    if let Err(error) = tokio::fs::write(&temp, text).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(RunError::Failed(format!(
            "写入 {} 失败：{error}",
            temp.display()
        )));
    }
    if let Err(error) = tokio::fs::rename(&temp, path).await {
        let _ = tokio::fs::remove_file(&temp).await;
        return Err(RunError::Failed(format!(
            "替换 {} 失败：{error}",
            path.display()
        )));
    }
    Ok(())
}

/// 一份已经落盘的在线字幕：纯文本给 `transcript.txt`，分段给视觉校验。
struct PreparedSubtitle {
    text: String,
    segments: Vec<Segment>,
}

/// 把一个已选中的在线字幕落到下载目录里，并返回可供总结使用的文本与分段。
///
/// 返回 `None` 表示字幕内容为空或解析不出文本；调用方会按未选中字幕处理，
/// 「下载字幕并代替转写」在这种情况下回退到 Whisper。
async fn prepare_subtitle(
    folder: &Path,
    choice: &SubtitleChoice,
    state: &Arc<Mutex<JobState>>,
    control: &Arc<JobControl>,
) -> Result<Option<PreparedSubtitle>, RunError> {
    check(control)?;
    set_phase(
        state,
        Phase::Downloading,
        PROGRESS_DOWNLOAD_END,
        format!("正在获取在线字幕 {}…", choice.label()),
    );
    let raw = subtitle_content(choice, control).await?;
    if raw.trim().is_empty() {
        crate::logger::warn(format!("在线字幕内容为空：{}", choice.label()));
        return Ok(None);
    }
    let path = folder.join(subtitle_file_name(choice));
    write_text_atomic(&path, &raw).await?;
    crate::logger::info(format!(
        "在线字幕已保存：{} · 文件 {}",
        choice.label(),
        path.display()
    ));
    let segments = transcript::parse_subtitle(&raw, &choice.extension);
    let text = if segments.is_empty() {
        subtitle_to_text(&raw, &choice.extension)
    } else {
        transcript::plain_text(&segments)
    };
    if text.trim().is_empty() {
        crate::logger::warn(format!("在线字幕解析后没有文本：{}", choice.label()));
        Ok(None)
    } else {
        Ok(Some(PreparedSubtitle { text, segments }))
    }
}

async fn subtitle_content(
    choice: &SubtitleChoice,
    control: &Arc<JobControl>,
) -> Result<String, RunError> {
    if let Some(data) = &choice.data {
        return Ok(data.clone());
    }
    let url = choice.url.clone().ok_or_else(|| {
        RunError::Failed(format!("字幕 {} 没有可用内容或下载地址", choice.label()))
    })?;
    crate::logger::info(format!(
        "下载在线字幕：{} · 主机 {}",
        choice.label(),
        host_of(&url)
    ));
    let result = tokio::task::spawn_blocking(move || fetch_subtitle_url(&url))
        .await
        .map_err(|error| RunError::Failed(format!("字幕下载任务异常：{error}")))?;
    check(control)?;
    result.map_err(RunError::Failed)
}

fn fetch_subtitle_url(url: &str) -> Result<String, String> {
    let mut response = ureq::get(url)
        .header("User-Agent", "Mozilla/5.0")
        .config()
        .proxy(ureq::Proxy::try_from_env())
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_recv_body(Some(SUBTITLE_TIMEOUT))
        .build()
        .call()
        .map_err(|error| format!("字幕下载失败：{error}"))?;
    crate::net::read_limited_body(response.body_mut().as_reader(), SUBTITLE_MAX_BYTES)
        .map_err(|error| format!("字幕下载失败：{error}"))
}

fn subtitle_file_name(choice: &SubtitleChoice) -> String {
    let language: String = choice
        .language
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let language = if language.is_empty() {
        "und".to_string()
    } else {
        language
    };
    let extension = if choice.extension.eq_ignore_ascii_case("vtt") {
        "vtt"
    } else {
        "srt"
    };
    format!("subtitle.{language}.{extension}")
}

/// 把 SRT / VTT / ASS 字幕转成适合交给总结模型的纯文本。
fn subtitle_to_text(content: &str, extension: &str) -> String {
    transcript::plain_text(&transcript::parse_subtitle(content, extension))
}

/// 把下载过程中的字节进度汇总成 2% ~ 70% 之间的总进度。
async fn forward_events(
    mut events: tokio::sync::broadcast::Receiver<Arc<DownloadEvent>>,
    state: Arc<Mutex<JobState>>,
) {
    let mut files: HashMap<u64, (u64, u64)> = HashMap::new();
    loop {
        match events.recv().await {
            Ok(event) => match &*event {
                DownloadEvent::DownloadProgress {
                    download_id,
                    downloaded_bytes,
                    total_bytes,
                    ..
                } => {
                    files.insert(*download_id, (*downloaded_bytes, *total_bytes));
                    let done: u64 = files.values().map(|(done, _)| *done).sum();
                    let total: u64 = files.values().map(|(_, total)| *total).sum();
                    {
                        // 已经进入转写阶段时，迟到的下载事件不该把进度拉回去。
                        let mut guard = state.lock_recovered();
                        report_download_progress(&mut guard, done, total);
                    }
                }
                DownloadEvent::DownloadCompleted {
                    download_id,
                    total_bytes,
                    ..
                } => {
                    let entry = files.entry(*download_id).or_insert((0, 0));
                    entry.0 = *total_bytes;
                    entry.1 = entry.1.max(*total_bytes);
                }
                _ => {}
            },
            // 落后丢事件不是错误：继续收，进度只是短暂跳一下。
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => break,
        }
    }
}

/// 一条流在日志里的称呼：说清是视频流、音频流还是音视频合流。
fn stream_kind(format: &yt_dlp::model::format::Format) -> &'static str {
    let kind = format.format_type();
    if kind.is_audio() {
        "音频流"
    } else if kind.is_video() {
        "视频流"
    } else if kind.is_audio_and_video() {
        "合流"
    } else {
        "媒体流"
    }
}

/// 站点分派表：命中 host 的页面走「自研下载器 + 该站 Referer」。
///
/// 新增站点只改这张表，别再把域名判断散进注释与 if 里。`suffix` 同时匹配裸域与
/// 子域；`evilbilibili.com` 这类只共享后缀的伪域名不会命中。
struct SiteRule {
    suffix: &'static str,
    referer: &'static str,
}

const SITE_RULES: &[SiteRule] = &[
    SiteRule {
        suffix: "bilibili.com",
        referer: "https://www.bilibili.com/",
    },
    SiteRule {
        suffix: "b23.tv",
        referer: "https://www.bilibili.com/",
    },
    SiteRule {
        suffix: "douyin.com",
        referer: crate::providers::douyin::DOUYIN_REFERER,
    },
    SiteRule {
        suffix: "iesdouyin.com",
        referer: crate::providers::douyin::DOUYIN_REFERER,
    },
];

/// 媒体流的防盗链要求请求带 `Referer`，取值只需要站点根地址。
///
/// 实测 `upos-*.bilivideo.com` 源站：无 Referer 一律 403，补上 Referer 立刻 206；
/// 而 `*.mcdn.bilivideo.cn` 边缘节点不校验，这就是同一台机器上时而成功、时而 403
/// 的原因 —— 分到热门视频的 PCDN 节点就过，分到源站就挂。抖音分享页给出的
/// `play` / `playwm` 直链也走同一套自带下载器。
fn stream_referer(page_url: &str) -> Option<&'static str> {
    let host = host_of(page_url);
    let host = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    SITE_RULES
        .iter()
        .find(|rule| host_matches(&host, rule.suffix))
        .map(|rule| rule.referer)
}

/// 下载通道：有站点 Referer 且是单文件直链才自己抓，其余交给 crate。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StreamLane {
    Native(&'static str),
    Crate,
}

fn stream_lane(referer: Option<&'static str>, direct: bool) -> StreamLane {
    match referer {
        Some(referer) if direct => StreamLane::Native(referer),
        _ => StreamLane::Crate,
    }
}

/// 单文件直链才自己抓：m3u8 / mpd 这类清单要按分片下载，仍交给 crate。
fn is_direct_media(format: &yt_dlp::model::format::Format) -> bool {
    format.download_info.manifest_url.is_none()
        && is_direct_url(format.download_info.url.as_deref())
}

fn is_direct_url(url: Option<&str>) -> bool {
    let Some(url) = url else {
        return false;
    };
    let path = url.split('?').next().unwrap_or(url);
    !path.ends_with(".m3u8") && !path.ends_with(".mpd")
}

/// 自己抓流时的进度累加：与 [`forward_events`] 同一套算法，按流累计字节再汇总，
/// 换算成 2% ~ 70% 的总进度。
#[derive(Clone, Default)]
struct StreamProgress {
    files: Arc<Mutex<HashMap<u64, (u64, u64)>>>,
    next_id: Arc<AtomicU64>,
}

impl StreamProgress {
    /// 给一条流分配编号：同一次任务里的多条流各记一份进度，汇总时一起算。
    fn begin(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    fn report(&self, id: u64, done: u64, total: u64, state: &Arc<Mutex<JobState>>) {
        let (sum_done, sum_total) = {
            let mut files = self.files.lock_recovered();
            files.insert(id, (done, total));
            let sum_done: u64 = files.values().map(|(done, _)| *done).sum();
            let sum_total: u64 = files.values().map(|(_, total)| *total).sum();
            (sum_done, sum_total)
        };
        {
            let mut guard = state.lock_recovered();
            report_download_progress(&mut guard, sum_done, sum_total);
        }
    }
}

/// 一条流的下载上下文：crate 下载器与自带下载器共用的那几样东西。
struct StreamTarget<'a> {
    downloader: &'a Downloader,
    state: &'a Arc<Mutex<JobState>>,
    control: &'a Arc<JobControl>,
    progress: &'a StreamProgress,
    /// 页面地址推导出来的 Referer；`None` 表示这个站点不需要防盗链头。
    referer: Option<&'static str>,
}

/// 下载一条媒体流，按站点选下载器。
///
/// 不能用 `Downloader::download_format_to_path`：它自建 Fetcher 时丢掉了
/// `format.download_info.http_headers`。改走下载管理器能把格式自带的头带过去，
/// 但 crate 的 `HttpHeaders` 里没有 `Referer` 字段 (反序列化时被静默丢弃)，
/// B 站的源站照样回 403，所以 B 站的流由 [`download_stream_http`] 自己直取。
async fn download_stream(
    target: &StreamTarget<'_>,
    format: &yt_dlp::model::format::Format,
    path: &Path,
) -> Result<(), RunError> {
    let url = format
        .download_info
        .url
        .clone()
        .ok_or_else(|| RunError::Failed("媒体流没有下载地址".to_string()))?;

    // 格式号与主机是排障的两把钥匙：失败时先看落在源站还是边缘节点、选中的是哪条流。
    let kind = stream_kind(format);
    let host = host_of(&url);
    let lane = stream_lane(target.referer, is_direct_media(format));
    let lane_label = match lane {
        StreamLane::Native(_) => "自带下载器 (附 Referer)",
        StreamLane::Crate => "crate 下载器",
    };
    crate::logger::info(format!(
        "下载{kind}：格式 {} · 主机 {host} · {lane_label}",
        format.format_id
    ));

    match lane {
        StreamLane::Native(referer) => {
            download_stream_http(target, format, &url, referer, path).await
        }
        StreamLane::Crate => download_stream_crate(target, format, &url, path).await,
    }
}

/// 走 crate 的下载管理器抓一条流。
///
/// 等待完成期间每 200 毫秒看一次取消开关，点了「终止」就取消这一路下载。
async fn download_stream_crate(
    target: &StreamTarget<'_>,
    format: &yt_dlp::model::format::Format,
    url: &str,
    path: &Path,
) -> Result<(), RunError> {
    let kind = stream_kind(format);
    let host = host_of(url);
    let control = target.control;
    let downloader = target.downloader;

    // 部分 CDN 会中途断开连接，crate 把 body 解码错误当作不可重试。这里整段重来一次：
    // 先删掉半截文件，再按同一个格式重新入队。
    let mut last_error = String::new();
    for attempt in 0..3 {
        check(control)?;
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let _ = tokio::fs::remove_file(path).await;
        let id = downloader
            .download_manager()
            .enqueue_with_headers(
                url,
                path.to_path_buf(),
                Some(DownloadPriority::Normal),
                Some(format.download_info.http_headers.clone()),
            )
            .await;

        let wait = downloader.wait_for_download(id);
        tokio::pin!(wait);
        let status = loop {
            tokio::select! {
                status = &mut wait => break status,
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    if control.is_cancelled() {
                        let _ = downloader.cancel_download(id).await;
                    }
                }
            }
        };

        check(control)?;
        match status {
            Some(DownloadStatus::Completed) => {
                // crate 直接把内容写进目标文件：同样核对一次，别把空体 / HTML 记成成品。
                if let Err(message) = validate_media_file(path) {
                    let _ = tokio::fs::remove_file(path).await;
                    return Err(RunError::Failed(format!(
                        "下载失败：{message} ({kind} · 格式 {} · 主机 {host})",
                        format.format_id
                    )));
                }
                return Ok(());
            }
            Some(DownloadStatus::Failed { reason }) => {
                // 每一次重试都记一条：403 这类失败只有第一次的原始状态码有用。
                // 裁剪查询串，签名直链不能原样落盘。
                let reason = redact_text(&reason);
                crate::logger::warn(format!(
                    "下载{kind}失败 (第 {} 次)：{reason} · 格式 {} · 主机 {host}",
                    attempt + 1,
                    format.format_id
                ));
                last_error = reason;
            }
            Some(DownloadStatus::Canceled) => return Err(RunError::Cancelled),
            _ => last_error = "下载没有正常结束".to_string(),
        }
    }
    Err(RunError::Failed(format!(
        "下载失败：{last_error} (格式 {} · 主机 {host})",
        format.format_id
    )))
}

/// 自带下载器的一次尝试：阻塞地把一条流写进文件。
struct FetchJob {
    url: String,
    http_headers: yt_dlp::model::format::HttpHeaders,
    referer: &'static str,
    /// 本次任务专用的临时文件；重试时从这里续传，成功后再改名成目标文件。
    part: PathBuf,
    /// 已经落在 `part` 里的字节数；0 表示从头下载。
    resume_from: u64,
    control: Arc<JobControl>,
    state: Arc<Mutex<JobState>>,
    progress: StreamProgress,
    id: u64,
}

/// 自带下载器的结果：写完了多少字节，或用户中途点了「终止」。
#[derive(Debug)]
enum FetchOutcome {
    Done(u64),
    Cancelled,
}

/// 自带下载器的失败原因：状态码单列，方便对 403 给出有针对性的提示。
#[derive(Debug)]
enum FetchFailure {
    Status {
        code: u16,
        retry_after: Option<Duration>,
    },
    Message(String),
}

impl FetchFailure {
    fn describe(&self) -> String {
        match self {
            Self::Status { code, .. } => format!("HTTP {code}"),
            // 错误里可能带着签名直链或密钥，落日志前统一脱敏。
            Self::Message(message) => redact_text(message),
        }
    }

    fn status(&self) -> Option<u16> {
        match self {
            Self::Status { code, .. } => Some(*code),
            Self::Message(_) => None,
        }
    }

    fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Status { retry_after, .. } => *retry_after,
            Self::Message(_) => None,
        }
    }
}

/// 一条流抓满一次：带 UA / Accept / Referer 直连 CDN，边收边写盘。
///
/// 有 `resume_from` 时带 `Range` 续传；失败不删 `.part`，交给重试循环决定是继续
/// 续传还是最终清掉。每收 128 KiB 一块，取消开关每块看一次，点了「终止」最迟
/// 一块之内就停。
fn fetch_stream(job: &FetchJob) -> Result<FetchOutcome, FetchFailure> {
    let mut request = ureq::get(&job.url)
        .header("User-Agent", &job.http_headers.user_agent)
        .header("Accept", &job.http_headers.accept)
        .header("Accept-Language", &job.http_headers.accept_language)
        .header("Referer", job.referer)
        .config()
        // 429 的 Retry-After 要从响应头里读，不能一遇到 4xx 就被 ureq 变成错误。
        .http_status_as_error(false)
        // ureq 默认就会读 ALL_PROXY / HTTPS_PROXY / HTTP_PROXY；写出来是为了说明
        // 这里是刻意跟随环境变量，而不是只走直连。
        .proxy(ureq::Proxy::try_from_env())
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_recv_body(Some(STREAM_BODY_TIMEOUT))
        .build();
    if job.resume_from > 0 {
        request = request.header("Range", &format!("bytes={}-", job.resume_from));
    }

    let mut response = request
        .call()
        .map_err(|error| FetchFailure::Message(format!("请求失败：{error}")))?;
    let status = response.status().as_u16();
    let retry_after_header = response
        .headers()
        .get("Retry-After")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let content_range_header = response
        .headers()
        .get("Content-Range")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);

    match status {
        200 | 206 => {}
        // 服务端认为断点不可满足：丢掉临时文件，下一次从头开始。
        416 => {
            let _ = std::fs::remove_file(&job.part);
            return Err(FetchFailure::Status {
                code: 416,
                retry_after: None,
            });
        }
        429 => {
            return Err(FetchFailure::Status {
                code: 429,
                retry_after: retry_after_header.as_deref().and_then(parse_retry_after),
            });
        }
        code => {
            return Err(FetchFailure::Status {
                code,
                retry_after: None,
            });
        }
    }

    // 200 = 服务端忽略了 Range，从头写；206 = 按 Content-Range 续写。
    let mut offset = job.resume_from;
    let total;
    if status == 200 {
        offset = 0;
        total = response.body().content_length().unwrap_or(0);
    } else {
        let (start, range_total) = content_range_header
            .as_deref()
            .and_then(parse_content_range)
            .ok_or_else(|| FetchFailure::Message("206 响应缺少 Content-Range".to_string()))?;
        if start != offset {
            return Err(FetchFailure::Message(format!(
                "206 响应的起点 {start} 与请求的 {offset} 不一致"
            )));
        }
        total = range_total.unwrap_or_else(|| {
            response
                .body()
                .content_length()
                .map(|remaining| offset + remaining)
                .unwrap_or(0)
        });
    }

    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true);
    if offset == 0 {
        options.truncate(true);
    } else {
        options.append(true);
    }
    let file = options
        .open(&job.part)
        .map_err(|error| FetchFailure::Message(format!("创建文件失败：{error}")))?;
    let mut writer = std::io::BufWriter::with_capacity(256 * 1024, file);
    let mut buffer = vec![0u8; 128 * 1024];
    let mut done = offset;
    let mut reader = response.body_mut().as_reader();

    loop {
        if job.control.is_cancelled() {
            return Ok(FetchOutcome::Cancelled);
        }
        let read = reader
            .read(&mut buffer)
            .map_err(|error| FetchFailure::Message(format!("读取响应体失败：{error}")))?;
        if read == 0 {
            break;
        }
        writer
            .write_all(&buffer[..read])
            .map_err(|error| FetchFailure::Message(format!("写入文件失败：{error}")))?;
        done += read as u64;
        job.progress.report(job.id, done, total, &job.state);
    }
    writer
        .flush()
        .map_err(|error| FetchFailure::Message(format!("写入文件失败：{error}")))?;

    // `content_length` 在 gzip 解压与 chunked 响应上是 `None`，只有长度可考时才比对。
    // 传输层在遇到提前断开时也会报错，但中间代理可能把断流收尾成一次干净的 EOF，
    // 所以这里再按实际字节数确认一次，别把半截文件当成功。
    if total > 0 && done != total {
        return Err(FetchFailure::Message(format!(
            "响应体不完整：收到 {done} / {total} 字节"
        )));
    }
    Ok(FetchOutcome::Done(done))
}

/// 从 `Content-Range: bytes 40-99/100` 里取出起点与总长；总长为 `*` 时返回 `None`。
fn parse_content_range(text: &str) -> Option<(u64, Option<u64>)> {
    let rest = text.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (start, _end) = range.split_once('-')?;
    let start = start.trim().parse().ok()?;
    let total = if total.trim() == "*" {
        None
    } else {
        Some(total.trim().parse().ok()?)
    };
    Some((start, total))
}

/// `Retry-After` 的秒数写法；日期写法少见，交给指数退避兜底。
fn parse_retry_after(text: &str) -> Option<Duration> {
    text.trim()
        .parse::<u64>()
        .ok()
        .map(|seconds| Duration::from_secs(seconds.min(60)))
}

/// 下载结果的最小校验：空文件与 HTML / XML 错误页不能算成功。
///
/// CDN 的签名失效、防盗链或限流常回 200 + 空体 / XML / HTML；只按字节数判断会把
/// 这类垃圾 rename 成成品并写进记录。已知容器按魔数核对，陌生容器只挡明显的文本。
fn validate_media_file(path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path)
        .map_err(|error| format!("无法读取下载结果 {}：{error}", path.display()))?;
    if meta.len() == 0 {
        return Err("下载结果是空文件".to_string());
    }
    let mut magic = [0u8; 12];
    let read = std::fs::File::open(path)
        .and_then(|mut file| file.read(&mut magic))
        .map_err(|error| format!("无法读取下载结果 {}：{error}", path.display()))?;
    let head = &magic[..read];
    if media_magic_matches(head) {
        return Ok(());
    }
    if looks_like_text(head) {
        return Err("下载结果看起来是网页或文本，不是媒体文件".to_string());
    }
    // 陌生容器：至少不是空文件，也不是明显的文本，交给后续 ffmpeg / 播放器判断。
    Ok(())
}

/// 常见媒体容器的魔数；`mp4` / `m4a` 的 `ftyp` 在偏移 4。
fn media_magic_matches(head: &[u8]) -> bool {
    if head.len() >= 8 && &head[4..8] == b"ftyp" {
        return true;
    }
    if head.starts_with(b"OggS")
        || head.starts_with(b"fLaC")
        || head.starts_with(b"RIFF")
        || head.starts_with(b"ID3")
        || head.starts_with(b"FLV")
        // Matroska / WebM 的 EBML 头。
        || head.starts_with(&[0x1a, 0x45, 0xdf, 0xa3])
    {
        return true;
    }
    // MP3 / AAC 的帧同步字。
    if head.len() >= 2 && head[0] == 0xff && (head[1] & 0xe0) == 0xe0 {
        return true;
    }
    // MPEG-TS 的同步字节。
    head.first() == Some(&0x47)
}

/// 明显是网页 / JSON / XML 的响应头：这些内容再长也不是媒体。
fn looks_like_text(head: &[u8]) -> bool {
    if head.starts_with(&[0xef, 0xbb, 0xbf]) {
        return true;
    }
    matches!(
        head.iter()
            .copied()
            .find(|byte| !byte.is_ascii_whitespace()),
        Some(b'<' | b'{' | b'[')
    )
}

/// 同目录的临时文件名：带进程号与进程内序号，双实例交错写也不会覆盖彼此。
fn temp_path(path: &Path, suffix: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(format!(".{}.{sequence}.{suffix}", std::process::id()));
    path.with_file_name(name)
}

/// 进程内自增 + 毫秒时间戳：同一毫秒内连续建两条记录也不会撞 id。
///
/// 记录 id 用来 `upsert`；只用毫秒时间戳时，同一毫秒或时钟回拨会让新记录
/// 顶掉旧记录行。
fn next_record_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed) & 0x000F_FFFF;
    (millis << 20) | sequence
}

/// 下载临时文件：与目标同目录，成功后原子改名。
fn part_path(path: &Path) -> PathBuf {
    let mut part = path.as_os_str().to_os_string();
    part.push(".part");
    PathBuf::from(part)
}

/// HTTP 流下载的重试策略：指数退避，429 的 `Retry-After` 优先且封顶。
#[derive(Clone, Copy)]
struct RetryPolicy {
    attempts: u32,
    base_delay: Duration,
    max_delay: Duration,
}

const HTTP_RETRY: RetryPolicy = RetryPolicy {
    attempts: 3,
    base_delay: Duration::from_secs(1),
    max_delay: Duration::from_secs(30),
};

/// 一次 HTTP 流下载的上下文；单独抽出来是为了让测试不碰真实的 `StreamTarget`。
struct HttpStream<'a> {
    url: &'a str,
    headers: &'a yt_dlp::model::format::HttpHeaders,
    referer: &'static str,
    path: &'a Path,
    control: &'a Arc<JobControl>,
    state: &'a Arc<Mutex<JobState>>,
    progress: &'a StreamProgress,
    id: u64,
    label: String,
}

#[derive(Debug)]
enum HttpDownloadError {
    Cancelled,
    Failed(FetchFailure),
}

/// 带 `.part` 续传与指数退避的下载循环。
///
/// 同一次任务内失败后保留 `.part`，下次尝试按文件长度发 `Range`；服务端回 200
/// 说明它不支持续传，就从头重写。最终失败或取消时清掉 `.part`，成功则原子改名。
async fn download_http_with_retries(
    stream: &HttpStream<'_>,
    policy: RetryPolicy,
) -> Result<u64, HttpDownloadError> {
    let part = part_path(stream.path);
    // 只续同一次任务：上一次运行留下的 .part 直接丢掉。
    let _ = tokio::fs::remove_file(&part).await;
    let mut last = FetchFailure::Message("没有发起请求".to_string());

    for attempt in 0..policy.attempts {
        if stream.control.is_cancelled() {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(HttpDownloadError::Cancelled);
        }
        if attempt > 0 {
            let exponent = (attempt - 1).min(10);
            let backoff = policy.base_delay.saturating_mul(1u32 << exponent);
            let delay = last.retry_after().unwrap_or(backoff).min(policy.max_delay);
            tokio::time::sleep(delay).await;
        }

        let resume_from = tokio::fs::metadata(&part)
            .await
            .map(|meta| meta.len())
            .unwrap_or(0);
        let job = FetchJob {
            url: stream.url.to_string(),
            http_headers: stream.headers.clone(),
            referer: stream.referer,
            part: part.clone(),
            resume_from,
            control: stream.control.clone(),
            state: stream.state.clone(),
            progress: stream.progress.clone(),
            id: stream.id,
        };
        let outcome = match tokio::task::spawn_blocking(move || fetch_stream(&job)).await {
            Ok(outcome) => outcome,
            Err(error) => {
                let _ = tokio::fs::remove_file(&part).await;
                return Err(HttpDownloadError::Failed(FetchFailure::Message(format!(
                    "下载任务异常：{error}"
                ))));
            }
        };
        if stream.control.is_cancelled() {
            let _ = tokio::fs::remove_file(&part).await;
            return Err(HttpDownloadError::Cancelled);
        }
        match outcome {
            Ok(FetchOutcome::Done(bytes)) => {
                // 200 + 空体 / HTML 错误页不能 rename 成成品：先按魔数核一次。
                if let Err(message) = validate_media_file(&part) {
                    let _ = tokio::fs::remove_file(&part).await;
                    return Err(HttpDownloadError::Failed(FetchFailure::Message(message)));
                }
                if let Err(error) = tokio::fs::rename(&part, stream.path).await {
                    let _ = tokio::fs::remove_file(&part).await;
                    return Err(HttpDownloadError::Failed(FetchFailure::Message(format!(
                        "替换目标文件失败：{error}"
                    ))));
                }
                return Ok(bytes);
            }
            Ok(FetchOutcome::Cancelled) => {
                let _ = tokio::fs::remove_file(&part).await;
                return Err(HttpDownloadError::Cancelled);
            }
            Err(failure) => {
                let reason = failure.describe();
                crate::logger::warn(format!(
                    "下载{}失败 (第 {} 次)：{reason}",
                    stream.label,
                    attempt + 1
                ));
                last = failure;
            }
        }
    }

    let _ = tokio::fs::remove_file(&part).await;
    Err(HttpDownloadError::Failed(last))
}

/// 自己抓流：请求头里补上 crate 丢掉的 `Referer`，B 站源站才肯给文件。
async fn download_stream_http(
    target: &StreamTarget<'_>,
    format: &yt_dlp::model::format::Format,
    url: &str,
    referer: &'static str,
    path: &Path,
) -> Result<(), RunError> {
    let kind = stream_kind(format);
    let host = host_of(url);
    let label = format!("{kind} · 格式 {} · 主机 {host}", format.format_id);
    let stream = HttpStream {
        url,
        headers: &format.download_info.http_headers,
        referer,
        path,
        control: target.control,
        state: target.state,
        progress: target.progress,
        id: target.progress.begin(),
        label: label.clone(),
    };

    match download_http_with_retries(&stream, HTTP_RETRY).await {
        Ok(bytes) => {
            crate::logger::info(format!("下载{label}完成：{bytes} 字节"));
            Ok(())
        }
        Err(HttpDownloadError::Cancelled) => Err(RunError::Cancelled),
        Err(HttpDownloadError::Failed(failure)) => {
            if failure.status() == Some(403) {
                // 补了 Referer 还 403，多半是这条清晰度要大会员登录态。
                crate::logger::warn(
                    "403 复查：Referer 已带上；若仍失败，该清晰度可能需要 cookies 登录",
                );
            }
            Err(RunError::Failed(format!(
                "下载失败：{} ({label})",
                failure.describe()
            )))
        }
    }
}

/// 音视频合流的格式：单独的视频流与音频流都取不到时的退路。
///
/// YouTube 启用 SABR 实验后，`web` / `web_embedded` 客户端只返回一个合流格式
/// (实测只剩 360p 的 18)，而 crate 的 `select_video_format` / `select_audio_format`
/// 只认纯视频流与纯音频流，两个都会返回 `None`。
fn muxed_format(video: &yt_dlp::model::Video) -> Option<&yt_dlp::model::format::Format> {
    video
        .formats
        .iter()
        .filter(|format| format.format_type().is_audio_and_video())
        .max_by_key(|format| format.video_resolution.height.unwrap_or(0))
}

/// 从合流文件里抽出音频：统一重编码成 AAC 的 `.m4a`。
///
/// 合流文件的音频可能是 AAC (mp4) 也可能是 Opus (webm)，直接 `-c copy` 到同一个
/// 容器里会失败；Whisper 服务对 m4a 没有额外要求，重编码一次最稳。
async fn extract_audio(ffmpeg: &Path, input: &Path, output: &Path) -> Result<(), String> {
    use std::process::Stdio;

    let mut command = tokio::process::Command::new(ffmpeg);
    command
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(input)
        .args(["-vn", "-c:a", "aac", "-b:a", "192k"])
        .arg(output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        // 取消 / 超时把 future 丢掉时，别把 ffmpeg 留在后台。
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let result = tokio::time::timeout(EXTRACT_AUDIO_TIMEOUT, command.output())
        .await
        .map_err(|_| format!("提取音频超时 ({} 秒)", EXTRACT_AUDIO_TIMEOUT.as_secs()))?
        .map_err(|error| format!("无法运行 ffmpeg：{error}"))?;
    if !result.status.success() {
        let message = String::from_utf8_lossy(&result.stderr).trim().to_string();
        return Err(format!("提取音频失败：{message}"));
    }
    Ok(())
}

/// Node.js 路径转成 yt-dlp 的 JS 运行时参数。
///
/// `--no-js-runtimes` 必须排在 `--js-runtimes` 前面：yt-dlp 默认启用 deno，而 deno 的
/// 优先级高于 node，不清空默认值的话，机器上一旦装了 deno，用户指定的 Node.js 就永远
/// 轮不到 (实测 `--js-runtimes=node:<路径>` 单独传时 verbose 里仍是 `deno-x.y.z`)。
///
/// 只挂在 [`fetch_video`] 上：取元数据这一步要过 YouTube 的 JS 挑战，而实际下载走的
/// 是 HTTP 直取，crate 的 `Downloader` 不会再起 yt-dlp。路径不存在就返回空：宁可不传，
/// 让 yt-dlp 按自己的默认行为找运行时。
fn js_runtime_args(node: Option<&Path>) -> Vec<String> {
    let Some(node) = node.filter(|path| path.is_file()) else {
        return Vec::new();
    };
    vec![
        "--no-js-runtimes".to_string(),
        format!("--js-runtimes=node:{}", node.display()),
    ]
}

/// 取元数据：先走 yt-dlp，抖音在 web 详情接口被反爬挡住时改走分享页兜底。
///
/// 抖音目前会对 `aweme/v1/web/aweme/detail/` 返回 403 (`Blocked by ArgusSecurityPlugin`)，
/// 连带了完整 `s_v_web_id` / `ttwid` 的 cookies 也不行；但移动分享页仍会把视频信息塞在
/// `window._ROUTER_DATA` 里，兜底就是解析这份 HTML，再拼成与 yt-dlp 相同的 [`Video`]。
async fn fetch_video(
    ytdlp: &Path,
    url: &str,
    cookies: Option<&Path>,
    node: Option<&Path>,
    state: &Arc<Mutex<JobState>>,
) -> Result<yt_dlp::model::Video, String> {
    match fetch_video_ytdlp(ytdlp, url, cookies, node).await {
        Ok(video) => Ok(video),
        Err(error) if crate::providers::douyin::is_douyin_url(url) => {
            crate::logger::warn(format!("yt-dlp 解析抖音失败，改用分享页兜底：{error}"));
            // 先告诉用户这是上游提取器的已知故障，而不是自己的 cookies 过期。
            set_phase(
                state,
                Phase::Fetching,
                PROGRESS_METADATA,
                "yt-dlp 抖音提取器已知故障，正在走分享页兜底…",
            );
            match crate::providers::douyin::fetch(url, cookies).await {
                Ok(video) => Ok(video),
                Err(fallback) => Err(douyin_fallback_error(&error, &fallback)),
            }
        }
        Err(error) => Err(error),
    }
}

/// 兜底也失败时把两条原因一起给出，中文说明在前，原始英文错误放在最后。
fn douyin_fallback_error(original: &str, fallback: &str) -> String {
    format!(
        "抖音解析失败：yt-dlp 抖音提取器已知故障；分享页兜底也失败：{} (原始错误：{})",
        redact_text(fallback),
        redact_text(original)
    )
}

/// 自己跑一次 `yt-dlp --dump-single-json`，返回原始 JSON。
///
/// 入口已经挡过一道；补下用的是记录里存的旧链接，这里再核一次。
async fn run_ytdlp_json(
    ytdlp: &Path,
    url: &str,
    cookies: Option<&Path>,
    node: Option<&Path>,
    extra_args: &[&str],
) -> Result<serde_json::Value, String> {
    use std::process::Stdio;

    if !crate::net::is_http_url(url) {
        return Err(format!(
            "不是有效的视频链接：{}",
            crate::net::redact_text(url)
        ));
    }

    let mut command = tokio::process::Command::new(ytdlp);
    command.args([
        "--no-progress",
        "--no-warnings",
        "--no-playlist",
        "--dump-single-json",
    ]);
    command.args(extra_args);
    if let Some(cookies) = cookies {
        command.arg(format!("--cookies={}", cookies.display()));
    }
    command.args(js_runtime_args(node));
    // `--` 之后一律按位置参数处理：旧记录里若存了以 `-` 开头的文本，
    // 也不会被 yt-dlp 当成选项解析。
    command
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // 超时把 future 丢掉时，yt-dlp 跟着结束。
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let output = tokio::time::timeout(METADATA_TIMEOUT, command.output())
        .await
        .map_err(|_| format!("yt-dlp 解析超时 ({} 秒)", METADATA_TIMEOUT.as_secs()))?
        .map_err(|error| format!("无法运行 yt-dlp：{error}"))?;
    if !output.status.success() {
        // yt-dlp 的报错常带签名链接，进状态栏前先裁掉查询串与密钥。
        let message = redact_text(String::from_utf8_lossy(&output.stderr).trim());
        return Err(if message.trim().is_empty() {
            format!("yt-dlp 退出码 {}", output.status.code().unwrap_or(-1))
        } else {
            format!("yt-dlp 解析失败：{}", message.trim())
        });
    }

    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("yt-dlp 输出不是合法 JSON：{error}"))
}

/// 检测在线字幕：让 yt-dlp 把字幕元数据一起吐出来，解析成可选列表。
pub fn spawn_subtitle_detection(
    request: SubtitleDetectRequest,
) -> tokio::sync::oneshot::Receiver<Result<SubtitleDetection, String>> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build();
        let result = match runtime {
            Ok(runtime) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                runtime.block_on(detect_subtitles(request))
            }))
            .unwrap_or_else(|payload| {
                Err(format!(
                    "字幕检测线程异常退出：{}",
                    crate::logger::panic_payload(&*payload)
                ))
            }),
            Err(error) => Err(format!("无法创建字幕检测运行时：{error}")),
        };
        let _ = sender.send(result);
    });
    receiver
}

async fn detect_subtitles(request: SubtitleDetectRequest) -> Result<SubtitleDetection, String> {
    let state = Arc::new(Mutex::new(JobState::default()));
    let control = Arc::new(JobControl::new());
    let ytdlp = ensure_ytdlp(request.ytdlp, &request.bin_dir, &state, &control)
        .await
        .map_err(|error| match error {
            RunError::Failed(message) => message,
            RunError::Cancelled => "字幕检测已取消".to_string(),
        })?;
    let value = run_ytdlp_json(
        &ytdlp,
        &request.url,
        request.cookies.as_deref(),
        request.node.as_deref(),
        &["--skip-download", "--write-subs", "--sub-langs", "all"],
    )
    .await?;
    let title = value
        .get("title")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let id = value
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("video");
    Ok(SubtitleDetection {
        title: clean_title(title, id),
        choices: parse_subtitle_choices(&value, &request.preferred_language),
    })
}

fn parse_subtitle_choices(value: &serde_json::Value, preferred: &str) -> Vec<SubtitleChoice> {
    let mut choices = Vec::new();
    collect_subtitle_entries(value.get("subtitles"), false, &mut choices);
    collect_subtitle_entries(value.get("automatic_captions"), true, &mut choices);
    choices.sort_by(|a, b| {
        subtitle_sort_score(b, preferred)
            .cmp(&subtitle_sort_score(a, preferred))
            .then_with(|| a.language.cmp(&b.language))
    });
    let mut seen = Vec::new();
    choices.retain(|choice| {
        let key = (choice.language.to_ascii_lowercase(), choice.automatic);
        if seen.contains(&key) {
            false
        } else {
            seen.push(key);
            true
        }
    });
    choices
}

fn collect_subtitle_entries(
    map: Option<&serde_json::Value>,
    automatic: bool,
    out: &mut Vec<SubtitleChoice>,
) {
    let Some(map) = map.and_then(serde_json::Value::as_object) else {
        return;
    };
    for (language, items) in map {
        let Some(items) = items.as_array() else {
            continue;
        };
        for item in items {
            let Some(object) = item.as_object() else {
                continue;
            };
            let extension = object
                .get("ext")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            if !matches!(extension.as_str(), "srt" | "vtt") {
                continue;
            }
            let data = object
                .get("data")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            let url = object
                .get("url")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            if data.is_none() && url.is_none() {
                continue;
            }
            out.push(SubtitleChoice {
                language: language.clone(),
                extension,
                name: object
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                automatic,
                data,
                url,
            });
        }
    }
}

fn subtitle_sort_score(choice: &SubtitleChoice, preferred: &str) -> (u8, u8, u8) {
    let manual = if choice.automatic { 0 } else { 1 };
    let language = choice.language.to_ascii_lowercase();
    let preferred = preferred.trim().to_ascii_lowercase();
    let language_score = if preferred.is_empty() || preferred == "auto" {
        if matches!(language.as_str(), "zh-hans" | "zh-cn") {
            5
        } else if language == "zh" {
            4
        } else if language.starts_with("zh-") {
            3
        } else if language.ends_with("-zh") {
            2
        } else if language.starts_with("en") {
            1
        } else {
            0
        }
    } else if language == preferred {
        5
    } else if language.starts_with(&format!("{preferred}-")) {
        4
    } else if language.ends_with(&format!("-{preferred}")) {
        3
    } else if language.starts_with(&preferred) {
        2
    } else {
        0
    };
    let format = if choice.extension == "srt" { 2 } else { 1 };
    (manual, language_score, format)
}

/// 自己跑一次 `yt-dlp --dump-single-json` 取元数据，再反序列化成 crate 的 [`Video`]。
///
/// 不走 `Downloader::fetch_video_infos` 是因为它的反序列化对 B 站不友好：B 站返回的
/// `duration` 是浮点数 (如 `212.393`)，而模型的字段是 `i64`，整份 JSON 会解析失败。
/// 这里先把这些整数字段收敛成整数，再交给同一个模型。
async fn fetch_video_ytdlp(
    ytdlp: &Path,
    url: &str,
    cookies: Option<&Path>,
    node: Option<&Path>,
) -> Result<yt_dlp::model::Video, String> {
    let mut value = run_ytdlp_json(ytdlp, url, cookies, node, &[]).await?;
    normalize_integers(&mut value);
    fill_video_defaults(&mut value);
    fill_thumbnail_defaults(&mut value);
    let mut video: yt_dlp::model::Video =
        serde_json::from_value(value).map_err(|error| format!("解析视频信息失败：{error}"))?;
    for format in &mut video.formats {
        format.video_id = Some(video.id.clone());
    }
    Ok(video)
}

/// 模型里几个非可选的字段在部分站点上不存在 (B 站就没有 `age_limit`)；缺的都补成中性值。
fn fill_video_defaults(value: &mut serde_json::Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    ensure_number(object, "age_limit", 0);
    ensure_string(object, "live_status", "");
    ensure_string(object, "extractor", "");
    ensure_string(object, "extractor_key", "");
    ensure_bool(object, "playable_in_embed", false);

    if !object
        .get("_version")
        .is_some_and(|version| version.is_object())
    {
        object.insert(
            "_version".to_string(),
            serde_json::json!({"version": "", "repository": ""}),
        );
    }
    if let Some(version) = object
        .get_mut("_version")
        .and_then(|value| value.as_object_mut())
    {
        ensure_string(version, "version", "");
        ensure_string(version, "repository", "");
    }
}

fn ensure_number(object: &mut serde_json::Map<String, serde_json::Value>, key: &str, value: i64) {
    if !object.get(key).is_some_and(|it| it.is_number()) {
        object.insert(key.to_string(), serde_json::json!(value));
    }
}

fn ensure_string(object: &mut serde_json::Map<String, serde_json::Value>, key: &str, value: &str) {
    if !object.get(key).is_some_and(|it| it.is_string()) {
        object.insert(key.to_string(), serde_json::json!(value));
    }
}

fn ensure_bool(object: &mut serde_json::Map<String, serde_json::Value>, key: &str, value: bool) {
    if !object.get(key).is_some_and(|it| it.is_boolean()) {
        object.insert(key.to_string(), serde_json::json!(value));
    }
}

/// 缩略图在模型里必须有 `url` / `preference` / `id` 三个字段，而 B 站只给 `url`。
fn fill_thumbnail_defaults(value: &mut serde_json::Value) {
    let Some(thumbnails) = value.get_mut("thumbnails").and_then(|it| it.as_array_mut()) else {
        return;
    };
    for thumbnail in thumbnails {
        let Some(object) = thumbnail.as_object_mut() else {
            continue;
        };
        object
            .entry("preference")
            .or_insert_with(|| serde_json::json!(0));
        object.entry("id").or_insert_with(|| serde_json::json!(""));
        object.entry("url").or_insert_with(|| serde_json::json!(""));
    }
}

/// 这些字段在模型里是整数，但部分站点会给出浮点；按字段名四舍五入成整数。
const INTEGER_FIELDS: &[&str] = &[
    "duration",
    "upload_date",
    "release_timestamp",
    "release_year",
    "view_count",
    "like_count",
    "dislike_count",
    "comment_count",
    "repost_count",
    "channel_follower_count",
    "concurrent_view_count",
    "age_limit",
    "filesize",
    "filesize_approx",
];

fn normalize_integers(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if INTEGER_FIELDS.contains(&key.as_str())
                    && let Some(number) = child.as_f64()
                {
                    *child = serde_json::json!(number.round() as i64);
                }
                normalize_integers(child);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                normalize_integers(item);
            }
        }
        _ => {}
    }
}

/// yt-dlp 与 ffmpeg 都放在配置目录的 `bin` 下；缺哪个由 crate 自己下载。
async fn ensure_ytdlp(
    ytdlp: Option<PathBuf>,
    bin_dir: &Path,
    state: &Arc<Mutex<JobState>>,
    control: &Arc<JobControl>,
) -> Result<PathBuf, RunError> {
    tokio::fs::create_dir_all(bin_dir)
        .await
        .map_err(|error| format!("无法创建工具目录 {}：{error}", bin_dir.display()))?;
    validate_local_binaries(bin_dir);

    // 解析顺序：设置里已找到的 (环境变量 / PATH / 手动指定 / 托管目录) → 托管目录 →
    // 自动下载。下载走的是后台线程，界面照常轮询进度。
    let ytdlp = match ytdlp.filter(|path| path.is_file()) {
        Some(path) => path,
        None => match resolve_ytdlp(bin_dir) {
            Some(path) => path,
            None => {
                set_phase(
                    state,
                    Phase::Preparing,
                    PROGRESS_TOOL_YTDLP,
                    "首次使用，正在下载 yt-dlp…",
                );
                let install = install_tool(
                    LibraryInstaller::new(bin_dir.to_path_buf()).install_youtube(None),
                    control,
                    INSTALL_TIMEOUT,
                )
                .await?;
                install.map_err(|error| {
                    RunError::Failed(format!("下载 yt-dlp 失败：{}", describe(&error)))
                })?
            }
        },
    };
    // 版本只记一次：日志里能看出这次跑的是哪个 yt-dlp，升级策略见 README。
    log_ytdlp_version(&ytdlp).await;
    Ok(ytdlp)
}

async fn ensure_binaries(
    request: &JobRequest,
    state: &Arc<Mutex<JobState>>,
    control: &Arc<JobControl>,
) -> Result<(PathBuf, PathBuf), RunError> {
    let bin_dir = &request.bin_dir;
    let ytdlp = ensure_ytdlp(request.ytdlp.clone(), bin_dir, state, control).await?;

    let ffmpeg = match request.ffmpeg.clone().filter(|path| path.is_file()) {
        Some(path) => path,
        None => match resolve_ffmpeg(bin_dir) {
            Some(path) => path,
            None => {
                set_phase(
                    state,
                    Phase::Preparing,
                    PROGRESS_TOOL_FFMPEG,
                    "首次使用，正在下载 ffmpeg…",
                );
                let install = install_tool(
                    LibraryInstaller::new(bin_dir.clone()).install_ffmpeg(None),
                    control,
                    INSTALL_TIMEOUT,
                )
                .await?;
                install.map_err(|error| {
                    RunError::Failed(format!("下载 ffmpeg 失败：{}", describe(&error)))
                })?
            }
        },
    };

    Ok((ytdlp, ffmpeg))
}

/// 首次下载工具：带预算，等待期间每 200 毫秒看一次取消开关。
///
/// 外层 `Err` 是超时 / 取消；内层保留 crate 自己的结果，调用方补上「下载哪个工具
/// 失败」的上下文。取消时可能留下半截的可执行文件，下次启动由
/// [`validate_local_binaries`] 删掉重下。
async fn install_tool<T, E, F>(
    future: F,
    control: &Arc<JobControl>,
    timeout: Duration,
) -> Result<Result<T, E>, RunError>
where
    F: std::future::Future<Output = Result<T, E>>,
{
    let mut future = std::pin::pin!(future);
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        tokio::select! {
            result = &mut future => return Ok(result),
            _ = tokio::time::sleep(INSTALL_POLL) => {
                if control.is_cancelled() {
                    return Err(RunError::Cancelled);
                }
                if tokio::time::Instant::now() >= deadline {
                    return Err(RunError::Failed(format!(
                        "下载工具超时 ({} 秒)",
                        timeout.as_secs()
                    )));
                }
            }
        }
    }
}

/// 读一次本次运行用的 yt-dlp 版本；15 秒没回就放弃，别把启动拖住。
async fn read_ytdlp_version(ytdlp: &Path) -> Result<String, String> {
    use std::process::Stdio;

    let mut command = tokio::process::Command::new(ytdlp);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = tokio::time::timeout(Duration::from_secs(15), command.output())
        .await
        .map_err(|_| "读取 yt-dlp 版本超时 (15 秒)".to_string())?
        .map_err(|error| format!("无法运行 yt-dlp --version：{error}"))?;
    if !output.status.success() {
        return Err(format!(
            "yt-dlp --version 退出码 {}",
            output.status.code().unwrap_or(-1)
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// 进程内只记一次版本；拿不到也只写一条 WARN，不影响下载。
async fn log_ytdlp_version(ytdlp: &Path) {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if LOGGED.swap(true, Ordering::SeqCst) {
        return;
    }
    match read_ytdlp_version(ytdlp).await {
        Ok(version) if version.is_empty() => {
            crate::logger::warn(format!("yt-dlp 版本：未输出 · 路径 {}", ytdlp.display()));
        }
        Ok(version) => {
            crate::logger::info(format!("yt-dlp 版本：{version} · 路径 {}", ytdlp.display()));
        }
        Err(error) => crate::logger::warn(format!(
            "读取 yt-dlp 版本失败：{error} · 路径 {}",
            ytdlp.display()
        )),
    }
}

/// 进程内只校验一次：上次运行若在下载中途被关掉，`bin` 下会留一个残缺的可执行文件，
/// 直接拿来用只会得到一句莫名其妙的报错。校验不过就删掉，让它重新下载。
fn validate_local_binaries(bin_dir: &Path) {
    static VALIDATED: AtomicBool = AtomicBool::new(false);
    if VALIDATED.swap(true, Ordering::SeqCst) {
        return;
    }
    for (name, arg) in [("yt-dlp", "--version"), ("ffmpeg", "-version")] {
        let path = bin_dir.join(executable_name(name));
        if path.is_file() && !binary_works(&path, arg) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn binary_works(path: &Path, arg: &str) -> bool {
    use std::process::Stdio;
    let mut command = std::process::Command::new(path);
    command
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.status().is_ok_and(|status| status.success())
}

fn executable_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn resolve_ytdlp(bin_dir: &Path) -> Option<PathBuf> {
    let local = bin_dir.join(executable_name("yt-dlp"));
    if local.is_file() {
        return Some(local);
    }
    tools::which("yt-dlp")
}

fn resolve_ffmpeg(bin_dir: &Path) -> Option<PathBuf> {
    let local = bin_dir.join(executable_name("ffmpeg"));
    if local.is_file() {
        return Some(local);
    }
    tools::which("ffmpeg")
}

fn set_phase(state: &Arc<Mutex<JobState>>, phase: Phase, progress: f32, detail: impl Into<String>) {
    let detail = detail.into();
    {
        let mut guard = state.lock_recovered();
        // 阶段变化记一条：界面上的文案可能刷得很快，日志里只要骨架。
        if guard.phase != phase {
            crate::logger::info(format!("阶段 {:?} → {:?}：{detail}", guard.phase, phase));
        }
        guard.phase = phase;
        guard.progress = progress;
        guard.detail = detail;
        guard.indeterminate = phase.is_indeterminate();
        guard.signal.bump();
    }
}

/// 把已下载字节写进进度；总量未知时只把进度条切成不确定态。
fn report_download_progress(state: &mut JobState, done: u64, total: u64) {
    if state.phase != Phase::Downloading {
        return;
    }
    match download_progress(done, total) {
        Some(progress) => {
            state.progress = progress;
            state.indeterminate = false;
        }
        None => state.indeterminate = true,
    }
    state.signal.bump();
}

/// 下载阶段内部的线性插值：2% ~ 70%；总量为 0 时返回 `None`，不假装确定。
fn download_progress(done: u64, total: u64) -> Option<f32> {
    if total == 0 {
        return None;
    }
    let ratio = (done as f32 / total as f32).clamp(0., 1.);
    Some(PROGRESS_DOWNLOAD_START + ratio * (PROGRESS_DOWNLOAD_END - PROGRESS_DOWNLOAD_START))
}

/// `Error::IO` 的 `Display` 不含底层原因，这里把整条 source 链拼出来。
fn describe(error: &yt_dlp::error::Error) -> String {
    use std::error::Error as _;
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !text.contains(&cause_text) {
            text.push_str(&format!(" (原因：{cause_text})"));
        }
        source = cause.source();
    }
    text
}

/// Windows 文件名不允许的字符、结尾点 / 空格与保留设备名都换成安全形式。
fn clean_title(title: &str, fallback: &str) -> String {
    const INVALID: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
    let replaced: String = title
        .chars()
        .map(|ch| {
            if INVALID.contains(&ch) || ch.is_control() {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_end_matches(['.', ' ']).trim();
    let limited: String = trimmed.chars().take(80).collect();
    // 截断可能正好落在点或空格上，收尾一次再交给建目录。
    let limited = limited.trim_end_matches(['.', ' ']).trim();
    let name = if limited.is_empty() {
        let fallback = fallback.trim();
        if fallback.is_empty() {
            "未命名视频".to_string()
        } else {
            fallback.to_string()
        }
    } else {
        limited.to_string()
    };
    avoid_reserved_device_name(name)
}

/// Windows 的保留设备名 (CON / NUL / COM1 …) 不能直接当目录名。
///
/// 大小写不敏感，且带扩展名也照样是设备 (`NUL.txt` 同样打不开)；命中时加 `_` 前缀，
/// 既保留原标题的可读性，又不会再被系统解释成设备。
fn avoid_reserved_device_name(name: String) -> String {
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    let stem = name.split('.').next().unwrap_or(&name).trim_end();
    if RESERVED
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        format!("_{name}")
    } else {
        name
    }
}

/// 下载失败或取消后的收尾：删掉新目录里没写进记录的文件，再删掉空目录。
///
/// 目录由 [`unique_folder`] 新建，里面的文件只可能来自本次任务，所以可以按记录
/// 反推「该留哪些」。前提是「每完成一步就立刻入账」：下载 / 抽出的音频一落到最终
/// 文件名就写进 `record.audio`，合流成功的视频也马上写进 `record.video`。这样合成
/// 失败时半截的 `video.mp4` 会被清掉，而已经下完的 `audio.*` 与合流成品会保留。
/// `remove_dir` 只在目录已经空了时才成功，不会误删别人的东西。
fn cleanup_partial_download(record: &DownloadRecord) {
    let folder = &record.folder;
    if folder.as_os_str().is_empty() {
        return;
    }
    let keep = [
        record.video.as_deref(),
        record.audio.as_deref(),
        record.transcript.as_deref(),
        record.summary.as_deref(),
    ];
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || keep.iter().flatten().any(|kept| *kept == path.as_path()) {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    let _ = std::fs::remove_dir(folder);
    if removed > 0 {
        crate::logger::info(format!(
            "失败收尾：清理 {} 的 {removed} 个中间文件",
            folder.display()
        ));
    }
}

/// Windows 传统路径上限 260；留出目录内文件名与 ` (999)` 后缀的余量。
const FOLDER_PATH_BUDGET: usize = 240;
const FOLDER_FILES_MARGIN: usize = 32;

/// 按下载根目录的深度动态缩短目录名，避免「短标题 + 深目录」拼出超长路径。
///
/// `clean_title` 只保证标题本身不超过 80 字符；根目录很深时 80 字符仍可能让
/// `video_stream.mp4` 这类中间文件越过 260。这里按根路径长度再收一次，预算按
/// 字节算 (CJK 的 UTF-16 长度更小，偏保守)。
fn fit_folder_name(root: &Path, name: &str) -> String {
    let root_len = root.as_os_str().to_string_lossy().len();
    let budget = FOLDER_PATH_BUDGET
        .saturating_sub(root_len + 1 + FOLDER_FILES_MARGIN)
        .max(8);
    // 预算按字节算：CJK 标题每个字占 3 字节，按字符截会低估路径长度。
    let mut trimmed = String::new();
    for ch in name.chars() {
        if trimmed.len() + ch.len_utf8() > budget {
            break;
        }
        trimmed.push(ch);
    }
    let trimmed = trimmed.trim_end_matches(['.', ' ']).trim();
    if trimmed.is_empty() {
        "未命名视频".to_string()
    } else {
        avoid_reserved_device_name(trimmed.to_string())
    }
}

/// 同名目录已存在时依次尝试 `标题 (2)`、`标题 (3)`。
///
/// 用 `create_dir` 原子占位：`exists()` 之后再建目录在双实例 / 并发写入时会撞进
/// 同一个目录，撞满 999 次后回退到已存在的那个更是直接共用。占位失败 (权限、
/// 路径过长) 时把候选路径交回去，让后续 `create_dir_all` 给出明确错误。
fn unique_folder(root: &Path, name: &str) -> PathBuf {
    let name = fit_folder_name(root, name);
    for index in 1..1000 {
        let candidate = if index == 1 {
            root.join(&name)
        } else {
            root.join(format!("{name} ({index})"))
        };
        match std::fs::create_dir(&candidate) {
            Ok(()) => return candidate,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return candidate,
        }
    }
    // 999 个候选全被占了：用时间戳兜底，仍然不放回已存在的目录。
    let fallback = root.join(format!("{name} ({})", next_record_id()));
    let _ = std::fs::create_dir(&fallback);
    fallback
}

/// 读取下载记录；文件缺失当作空列表，内容损坏则留档并逐条抢救。
///
/// 记录是用户唯一能看见「下过什么」的地方，不能因为一处截断就整份丢掉：
/// 先把坏文件改名成 `downloads.corrupt-<时间>.json`，再从原文里逐个扫出完整的
/// 记录对象，救回来多少算多少。**只有留档成功才写回**：留档失败时原文件是用户
/// 手里唯一的一份，不能被抢救出的子集覆盖。
pub fn load_records(path: &Path) -> Vec<DownloadRecord> {
    let mut records = load_records_raw(path);
    // 存在性在这里算一次，界面重绘与排序直接用缓存。
    for record in &mut records {
        record.refresh_presence();
    }
    records
}

fn load_records_raw(path: &Path) -> Vec<DownloadRecord> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            crate::logger::error(format!("读取 {} 失败：{error}", path.display()));
            return Vec::new();
        }
    };
    match serde_json::from_str::<RecordsFile>(&text) {
        Ok(file) => file.prepare().records,
        // 老版本是裸数组：读得出来就继续用，下次保存会自动升级成带 version 的对象。
        Err(primary) => match serde_json::from_str::<Vec<DownloadRecord>>(&text) {
            Ok(records) => records,
            Err(_) => {
                let recovery = recover_corrupt_records(path, &text, &primary);
                if !recovery.written {
                    crate::logger::error("下载记录保持原样：留档失败，抢救结果只保留在本次运行");
                }
                recovery.records
            }
        },
    }
}

/// 一次损坏记录的抢救结果。
struct CorruptRecovery {
    records: Vec<DownloadRecord>,
    /// 抢救结果是否真的写回了原路径；留档失败时为 `false`。
    written: bool,
}

/// 留档 → 抢救 → 视情况写回。留档失败时跳过写回，原件保持不动。
fn recover_corrupt_records(
    path: &Path,
    text: &str,
    parse_error: &serde_json::Error,
) -> CorruptRecovery {
    let backup = preserve_corrupt_records(path);
    let records = salvage_records(text);
    match &backup {
        Some(backup) => {
            crate::logger::error(format!(
                "下载记录解析失败：{parse_error}；原文件已留档为 {}，抢救出 {} 条记录",
                backup.display(),
                records.len()
            ));
            // 坏文件已经留档，原路径继续放一份可用的。
            let written = save_records(path, &records);
            CorruptRecovery { records, written }
        }
        None => {
            crate::logger::error(format!(
                "下载记录解析失败：{parse_error}；留档失败，未写回，抢救出 {} 条记录仍保留在内存里",
                records.len()
            ));
            CorruptRecovery {
                records,
                written: false,
            }
        }
    }
}

/// 当前 downloads.json schema 版本；记录结构变化时递增，并在 [`RecordsFile::migrate`] 里迁移。
const RECORDS_VERSION: u32 = 1;

/// 记录文件顶层形状：v1 起是 `{version, records}`，老版本是裸数组。
#[derive(Serialize, Deserialize)]
struct RecordsFile {
    #[serde(default = "current_records_version")]
    version: u32,
    #[serde(default)]
    records: Vec<DownloadRecord>,
}

fn current_records_version() -> u32 {
    RECORDS_VERSION
}

impl RecordsFile {
    fn with_version(version: u32, records: Vec<DownloadRecord>) -> Self {
        Self { version, records }
    }

    /// 读入前的版本处理：更高版本只提示，低版本按当前版本补齐。
    fn prepare(mut self) -> Self {
        if self.version > RECORDS_VERSION {
            crate::logger::warn(format!(
                "下载记录版本 {} 高于本程序支持的 {RECORDS_VERSION}；未知字段会被忽略，写回时这些字段会丢失",
                self.version
            ));
        }
        self.migrate();
        self
    }

    /// 迁移点：以后改记录结构时按 `version` 逐级升级，再统一写回当前版本。
    fn migrate(&mut self) {
        if self.version == 0 {
            self.version = 1;
        }
        self.version = self.version.max(RECORDS_VERSION);
    }
}

/// 把损坏的记录文件改名留档；返回留档路径，改名失败时返回 `None`。
fn preserve_corrupt_records(path: &Path) -> Option<PathBuf> {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "downloads".to_string());
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S%.3f");
    for attempt in 0..100 {
        let name = if attempt == 0 {
            format!("{stem}.corrupt-{stamp}.json")
        } else {
            format!("{stem}.corrupt-{stamp}-{attempt}.json")
        };
        let backup = path.with_file_name(name);
        if backup.exists() {
            continue;
        }
        match std::fs::rename(path, &backup) {
            Ok(()) => return Some(backup),
            Err(error) => {
                crate::logger::error(format!("下载记录留档到 {} 失败：{error}", backup.display()));
                return None;
            }
        }
    }
    None
}

/// 从损坏的文本里逐个扫出完整的记录对象。
///
/// 只认花括号配平的片段，字符串里的 `{}` 按转义规则跳过；外层若是
/// `{version, records}` 包装，外层解析失败后会继续往里扫。最后一个被截断的
/// 对象因为配不平会被丢弃，前面的记录仍能救回来。
fn salvage_records(text: &str) -> Vec<DownloadRecord> {
    let mut records = Vec::new();
    let mut cursor = 0;
    while let Some(offset) = text[cursor..].find('{') {
        let start = cursor + offset;
        let Some(end) = balanced_object_end(text, start) else {
            break;
        };
        match serde_json::from_str::<DownloadRecord>(&text[start..=end]) {
            Ok(record) => {
                records.push(record);
                cursor = end + 1;
            }
            // 可能是包装对象：往里走一步，继续找记录对象。
            Err(_) => cursor = start + 1,
        }
    }
    records
}

/// 从 `start` 处的 `{` 找到与之配平的 `}` 的字节下标。
fn balanced_object_end(text: &str, start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, ch) in text[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(start + offset);
                }
            }
            _ => {}
        }
    }
    None
}

/// 读出现有记录文件的版本号；文件不存在或读不出来时返回 `None`。
fn existing_records_version(path: &Path) -> Option<u32> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    value
        .get("version")
        .and_then(serde_json::Value::as_u64)
        .and_then(|version| u32::try_from(version).ok())
}

/// 写回下载记录：先写同目录的临时文件，再原子替换，避免写一半留下坏 JSON。
///
/// 返回是否真的写成功：损坏记录的抢救流程要靠它决定「原件是否已被安全留档」。
pub fn save_records(path: &Path, records: &[DownloadRecord]) -> bool {
    // 更高版本的记录文件保留它原来的版本号：降级写回会让新版本程序认不出
    // 自己写过什么，也会掩盖「未知字段已经丢了」这件事。
    let version = existing_records_version(path)
        .unwrap_or(RECORDS_VERSION)
        .max(RECORDS_VERSION);
    let text =
        match serde_json::to_string_pretty(&RecordsFile::with_version(version, records.to_vec())) {
            Ok(text) => text,
            Err(error) => {
                crate::logger::error(format!("下载记录序列化失败：{error}"));
                return false;
            }
        };
    if let Some(parent) = path.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        crate::logger::error(format!("无法创建目录 {}：{error}", parent.display()));
        return false;
    }
    // 临时文件与目标同目录，`rename` 才是同卷的原子替换。
    let temp = temp_path(path, "json.tmp");
    if let Err(error) = std::fs::write(&temp, text) {
        crate::logger::error(format!("写入 {} 失败：{error}", temp.display()));
        let _ = std::fs::remove_file(&temp);
        return false;
    }
    if let Err(error) = std::fs::rename(&temp, path) {
        crate::logger::error(format!("替换下载记录 {} 失败：{error}", path.display()));
        let _ = std::fs::remove_file(&temp);
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::{
        DownloadAction, DownloadQuality, FetchFailure, HttpDownloadError, HttpStream, JobControl,
        JobOutcome, JobSession, JobState, PollAction, RetryPolicy, StreamLane, StreamProgress,
        SubtitleChoice, SubtitleDetectRequest, SubtitleMode, clean_title, cleanup_partial_download,
        douyin_fallback_error, download_progress, is_direct_url, js_runtime_args, load_records,
        parse_content_range, parse_retry_after, parse_subtitle_choices, redact_urls,
        report_download_progress, save_records, stream_lane, stream_referer, subtitle_file_name,
        subtitle_to_text, unique_folder,
    };
    use std::io::{Read as _, Write as _};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    /// 目录里是否还有任何临时文件。
    fn no_temp_files(dir: &std::path::Path) -> bool {
        std::fs::read_dir(dir)
            .map(|entries| {
                !entries
                    .flatten()
                    .any(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            })
            .unwrap_or(true)
    }

    fn empty_outcome() -> JobOutcome {
        JobOutcome {
            record: None,
            summary: None,
            error: None,
            cancelled: false,
        }
    }

    #[test]
    fn a_stale_job_id_is_ignored() {
        let mut session = JobSession::default();
        let first = session.start();
        let second = session.start();
        assert_ne!(first, second, "每次开始都该分配新编号");

        assert!(matches!(
            session.poll(first, Some(empty_outcome())),
            PollAction::Ignore
        ));
        assert_eq!(session.active(), Some(second));
        assert!(matches!(session.poll(second, None), PollAction::Continue));
    }

    #[test]
    fn cancel_waits_for_the_result_and_finishes_once() {
        let mut session = JobSession::default();
        let id = session.start();
        assert!(session.request_cancel());
        assert!(!session.request_cancel(), "已经在终止中，不再重复置位");
        assert!(matches!(session.poll(id, None), PollAction::WaitForResult));

        match session.poll(id, Some(empty_outcome())) {
            PollAction::Finish { cancelled, .. } => assert!(cancelled),
            _ => panic!("收到结果后应当结束"),
        }
        assert_eq!(session.active(), None);
        assert!(!session.cancel_requested());
        assert!(
            matches!(session.poll(id, None), PollAction::Ignore),
            "结束后的重复轮询不能再收一次"
        );
    }

    #[test]
    fn finishing_clears_the_session_for_the_next_job() {
        let mut session = JobSession::default();
        let first = session.start();
        session.finish();
        assert_eq!(session.active(), None);
        session.finish();
        assert_eq!(session.active(), None);

        let second = session.start();
        assert_ne!(first, second);
        assert_eq!(session.active(), Some(second));
    }

    #[test]
    fn a_failed_outcome_finishes_the_session_with_its_error() {
        let mut session = JobSession::default();
        let id = session.start();
        let outcome = JobOutcome {
            error: Some("测试失败".to_string()),
            ..empty_outcome()
        };
        match session.poll(id, Some(outcome)) {
            PollAction::Finish { outcome, cancelled } => {
                assert!(!cancelled);
                assert_eq!(outcome.error.as_deref(), Some("测试失败"));
            }
            _ => panic!("失败结果也应当结束会话"),
        }
        assert!(matches!(session.poll(id, None), PollAction::Ignore));
    }

    #[test]
    fn cancellation_is_seen_at_every_phase_boundary() {
        let control = JobControl::new();
        assert!(super::check(&control).is_ok(), "未点终止时检查点应当放行");
        control.cancel();
        assert!(matches!(
            super::check(&control),
            Err(super::RunError::Cancelled)
        ));
    }

    #[test]
    fn a_cancelled_job_keeps_the_session_until_its_result_arrives() {
        let mut session = super::JobSession::default();
        let id = session.start();
        assert!(session.request_cancel());
        // 终止不再立刻释放会话：旧线程可能还在转写，且它仍要把已落盘的记录交回来。
        assert_eq!(session.active(), Some(id));
        assert!(matches!(
            session.poll(id, None),
            super::PollAction::WaitForResult
        ));

        let mut record = super::DownloadRecord::new("https://example.com/v");
        record.audio = Some(std::path::PathBuf::from("C:/videos/audio.m4a"));
        let outcome = super::JobOutcome {
            record: Some(record),
            cancelled: true,
            ..empty_outcome()
        };
        match session.poll(id, Some(outcome)) {
            super::PollAction::Finish { outcome, cancelled } => {
                assert!(cancelled, "用户点过终止，收尾时要标成 cancelled");
                assert!(outcome.record.is_some(), "终止时已经落盘的记录不能被丢掉");
            }
            _ => panic!("结果抵达后必须结束会话"),
        }
        assert_eq!(session.active(), None);
        // 收尾完成后才允许新任务接手同一个下载目录与 Whisper 服务。
        let second = session.start();
        assert_ne!(id, second);
        assert_eq!(session.active(), Some(second));
    }

    #[test]
    fn transcription_budget_grows_with_the_video_duration() {
        assert_eq!(
            super::transcription_budget(None),
            super::DEFAULT_TRANSCRIBE_BUDGET,
            "时长未知时用默认预算"
        );
        assert_eq!(
            super::transcription_budget(Some(600)),
            Duration::from_secs(1200),
            "十分钟的视频给二十分钟预算"
        );
        assert_eq!(
            super::transcription_budget(Some(100_000)),
            super::MAX_TRANSCRIBE_BUDGET,
            "长视频也不能无限等"
        );
    }

    #[test]
    fn documented_download_timeouts_match_the_code() {
        assert_eq!(super::METADATA_TIMEOUT.as_secs(), 600);
        assert_eq!(super::EXTRACT_AUDIO_TIMEOUT.as_secs(), 600);
        assert_eq!(super::HTTP_RETRY.attempts, 3, "三次尝试 = 重试两次");
        assert_eq!(super::INSTALL_TIMEOUT.as_secs(), 600);
    }

    /// 首次下载工具既要有预算，也要能及时响应「终止」。
    #[tokio::test]
    async fn a_hung_tool_install_times_out_and_honors_cancel() {
        let control = Arc::new(JobControl::new());
        let timed_out = super::install_tool(
            std::future::pending::<Result<(), String>>(),
            &control,
            Duration::from_millis(100),
        )
        .await;
        assert!(
            matches!(timed_out, Err(super::RunError::Failed(message)) if message.contains("超时")),
            "挂起的安装必须按超时收尾"
        );

        let control = Arc::new(JobControl::new());
        let setter = control.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            setter.cancel();
        });
        let cancelled = super::install_tool(
            std::future::pending::<Result<(), String>>(),
            &control,
            Duration::from_secs(30),
        )
        .await;
        assert!(
            matches!(cancelled, Err(super::RunError::Cancelled)),
            "点了终止要按取消收尾"
        );
    }

    #[test]
    fn download_progress_is_monotonic_and_indeterminate_without_a_total() {
        assert_eq!(download_progress(0, 0), None, "总量未知时不能假装确定");
        assert_eq!(download_progress(0, 100), Some(2.0));
        assert_eq!(download_progress(50, 100), Some(36.0));
        assert_eq!(download_progress(100, 100), Some(70.0));
        assert_eq!(download_progress(200, 100), Some(70.0), "超出总量要夹住");

        let mut state = JobState {
            phase: super::Phase::Downloading,
            ..Default::default()
        };
        report_download_progress(&mut state, 0, 0);
        assert!(state.indeterminate, "没有总量时进度条要保持不确定态");
        report_download_progress(&mut state, 25, 100);
        assert!(!state.indeterminate);
        assert_eq!(state.progress, 19.0);

        // 已经进入转写阶段：迟到的下载事件不能把进度拉回去。
        let mut later = JobState {
            phase: super::Phase::Transcribing,
            progress: 74.0,
            ..Default::default()
        };
        report_download_progress(&mut later, 0, 0);
        assert!(!later.indeterminate);
        assert_eq!(later.progress, 74.0);
    }

    #[test]
    fn bilibili_pages_get_a_referer_and_others_do_not() {
        let bilibili = Some("https://www.bilibili.com/");
        assert_eq!(
            stream_referer("https://www.bilibili.com/video/BV147m1BsEbb"),
            bilibili
        );
        assert_eq!(stream_referer("https://bilibili.com/video/BV1x"), bilibili);
        assert_eq!(stream_referer("https://b23.tv/abc"), bilibili);
        // 域名大小写不敏感。
        assert_eq!(
            stream_referer("https://WWW.BILIBILI.COM/video/BV1"),
            bilibili
        );
        assert_eq!(stream_referer("https://www.youtube.com/watch?v=x"), None);
        // 只认域名后缀，别把伪域名与只是包含站名的域名放进来。
        assert_eq!(stream_referer("https://bilibili.com.evil.example/v"), None);
        assert_eq!(stream_referer("https://evilbilibili.com/v"), None);
        assert_eq!(stream_referer("https://notbilibili.com/v"), None);
        assert_eq!(stream_referer("https://b23.tv.evil.example/v"), None);
    }

    #[test]
    fn the_lane_table_keeps_direct_streams_on_the_native_downloader() {
        let bilibili = stream_referer("https://www.bilibili.com/video/BV1x");
        assert_eq!(
            stream_lane(bilibili, true),
            StreamLane::Native("https://www.bilibili.com/")
        );
        // m3u8 / mpd 这类清单即使站点命中 Referer 规则，也交给 crate。
        assert_eq!(stream_lane(bilibili, false), StreamLane::Crate);
        // 没有站点规则的直链仍走 crate。
        assert_eq!(stream_lane(None, true), StreamLane::Crate);

        assert!(!is_direct_url(Some("https://cdn.example/x.m3u8?e=1")));
        assert!(!is_direct_url(Some("https://cdn.example/x.mpd")));
        assert!(is_direct_url(Some("https://cdn.example/x.m4s?e=1")));
        assert!(is_direct_url(Some("https://cdn.example/x.mp4")));
        assert!(!is_direct_url(None));
    }

    #[test]
    fn douyin_pages_get_the_douyin_referer() {
        let douyin = Some("https://www.douyin.com/");
        assert_eq!(
            stream_referer("https://www.douyin.com/video/0000000000000000000"),
            douyin
        );
        assert_eq!(stream_referer("https://v.douyin.com/W0wo60dbWgo/"), douyin);
        assert_eq!(
            stream_referer("https://www.iesdouyin.com/share/video/123/"),
            douyin
        );
        assert_eq!(stream_referer("https://douyin.com.evil.example/v"), None);
    }

    #[test]
    fn douyin_fallback_errors_lead_with_the_known_issue() {
        let message = douyin_fallback_error(
            "Fresh cookies (not necessarily logged in) are needed",
            "cookies.txt 里没有可用于 iesdouyin.com 的 cookies",
        );
        assert!(
            message.starts_with("抖音解析失败：yt-dlp 抖音提取器已知故障"),
            "中文说明要排在最前面：{message}"
        );
        assert!(message.contains("分享页兜底也失败"));
        assert!(message.contains("Fresh cookies"));
        assert!(message.contains("iesdouyin.com"));
    }

    #[test]
    fn task_labels_do_not_carry_query_parameters() {
        let task = super::JobTask::Download {
            url: "https://www.bilibili.com/video/BV1?upsig=secret&e=123".to_string(),
            cookies: None,
            action: DownloadAction::AudioOnly,
            quality: DownloadQuality::Best,
            subtitle_mode: super::SubtitleMode::Ignore,
            subtitle: None,
        };
        let label = super::describe_task(&task);
        assert!(
            label.contains("https://www.bilibili.com/video/BV1"),
            "{label}"
        );
        assert!(!label.contains("upsig="), "任务名不能带签名参数：{label}");
        assert!(
            !label.contains("e=123"),
            "任务名不能带 tracking 参数：{label}"
        );
    }

    #[test]
    fn signed_query_strings_are_stripped_from_errors() {
        let text = "request http://cdn.example/x.m4s?upsig=secret&e=123 failed";
        let cleaned = redact_urls(text);
        assert_eq!(cleaned, "request http://cdn.example/x.m4s failed");
        assert!(!cleaned.contains("upsig="));
        assert!(!cleaned.contains("e=123"));
        // 没有 URL 的普通错误原样保留。
        assert_eq!(
            redact_urls("读取响应体失败：连接重置"),
            "读取响应体失败：连接重置"
        );
    }

    #[test]
    fn content_range_and_retry_after_are_parsed() {
        assert_eq!(
            parse_content_range("bytes 40-99/100"),
            Some((40, Some(100)))
        );
        assert_eq!(parse_content_range("bytes 0-9/*"), Some((0, None)));
        assert_eq!(parse_content_range("items 0-9/10"), None);
        assert_eq!(parse_retry_after("7"), Some(Duration::from_secs(7)));
        assert_eq!(parse_retry_after(" 120 "), Some(Duration::from_secs(60)));
        assert_eq!(parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"), None);
    }

    #[test]
    fn js_runtime_is_only_passed_for_an_existing_node() {
        let dir = std::env::temp_dir().join("video-toolbox-js-runtime");
        std::fs::create_dir_all(&dir).unwrap();
        let node = dir.join("node.exe");
        std::fs::write(&node, b"").unwrap();

        // 顺序不能换：先清空 yt-dlp 默认启用的 deno，再挂上 node。
        let expected = vec![
            "--no-js-runtimes".to_string(),
            format!("--js-runtimes=node:{}", node.display()),
        ];
        assert_eq!(js_runtime_args(Some(&node)), expected);
        assert!(js_runtime_args(Some(&dir.join("missing.exe"))).is_empty());
        assert!(js_runtime_args(None).is_empty());
    }

    #[test]
    fn quality_indices_map_to_yt_dlp_selectors() {
        assert_eq!(DownloadQuality::from_index(0), DownloadQuality::Best);
        assert_eq!(DownloadQuality::from_index(1), DownloadQuality::High);
        assert_eq!(DownloadQuality::from_index(2), DownloadQuality::Medium);
        assert_eq!(DownloadQuality::from_index(3), DownloadQuality::Low);
        assert_eq!(
            DownloadQuality::High.video_quality(),
            yt_dlp::model::selector::VideoQuality::High
        );
    }

    #[test]
    fn actions_map_to_their_file_set() {
        let audio_summary = DownloadAction::from_index(DownloadAction::DEFAULT_INDEX);
        assert_eq!(audio_summary, DownloadAction::AudioWithSummary);
        assert!(audio_summary.wants_audio());
        assert!(!audio_summary.wants_video());
        assert!(audio_summary.wants_transcript());

        let video_summary = DownloadAction::from_index(3);
        assert!(video_summary.wants_video());
        assert!(video_summary.wants_audio());

        let video_only = DownloadAction::from_index(0);
        assert!(video_only.wants_video());
        assert!(!video_only.wants_audio());
        assert!(!video_only.wants_summary());
    }

    #[test]
    fn only_force_visual_mode_upgrades_audio_summary_to_download_video() {
        use crate::config::VisualCheckMode;
        assert_eq!(
            super::effective_download_action(
                VisualCheckMode::Force,
                DownloadAction::AudioWithSummary
            ),
            DownloadAction::VideoWithSummary
        );
        assert_eq!(
            super::effective_download_action(
                VisualCheckMode::FullDownload,
                DownloadAction::AudioWithSummary
            ),
            DownloadAction::AudioWithSummary
        );
        assert_eq!(
            super::effective_download_action(
                VisualCheckMode::Off,
                DownloadAction::AudioWithSummary
            ),
            DownloadAction::AudioWithSummary
        );
        assert_eq!(
            super::effective_download_action(VisualCheckMode::Force, DownloadAction::AudioOnly),
            DownloadAction::AudioOnly
        );
    }

    #[test]
    fn subtitle_modes_match_the_dropdown() {
        assert_eq!(SubtitleMode::DEFAULT_INDEX, 0);
        assert_eq!(SubtitleMode::from_index(0), SubtitleMode::Ignore);
        assert_eq!(SubtitleMode::from_index(1), SubtitleMode::DownloadOnly);
        assert_eq!(SubtitleMode::from_index(2), SubtitleMode::UseForTranscript);
        assert!(!SubtitleMode::Ignore.wants_subtitle());
        assert!(SubtitleMode::DownloadOnly.wants_subtitle());
        assert!(!SubtitleMode::DownloadOnly.uses_for_transcript());
        assert!(SubtitleMode::UseForTranscript.uses_for_transcript());
    }

    #[test]
    fn subtitle_choices_skip_danmaku_and_prefer_chinese_srt() {
        let value = serde_json::json!({
            "subtitles": {
                "danmaku": [{"ext": "xml", "url": "https://example.com/danmaku.xml"}],
                "ai-zh": [{"ext": "srt", "data": "ai"}],
                "zh-Hans": [{"ext": "srt", "data": "manual"}],
                "en": [{"ext": "vtt", "url": "https://example.com/en.vtt"}]
            },
            "automatic_captions": {
                "zh-Hans": [{"ext": "vtt", "url": "https://example.com/auto.vtt"}]
            }
        });
        let choices = parse_subtitle_choices(&value, "auto");
        assert!(choices.iter().all(|choice| choice.extension != "xml"));
        assert_eq!(choices[0].language, "zh-Hans");
        assert!(!choices[0].automatic);
        assert_eq!(choices[0].data.as_deref(), Some("manual"));
        assert!(choices.iter().any(|choice| choice.language == "ai-zh"));

        let english = parse_subtitle_choices(&value, "en");
        assert_eq!(english[0].language, "en");
        assert_eq!(english[0].extension, "vtt");
    }

    #[test]
    fn subtitle_text_is_extracted_from_srt_and_vtt() {
        let srt = "1\r\n00:00:01,000 --> 00:00:02,000\r\n你好 <i>世界</i>\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\n第二句\r\n";
        assert_eq!(subtitle_to_text(srt, "srt"), "你好 世界\n第二句");

        let vtt =
            "WEBVTT\n\nNOTE skip this\n\n1\n00:00:01.000 --> 00:00:02.000\nHello <c>world</c>\n";
        assert_eq!(subtitle_to_text(vtt, "vtt"), "Hello world");
        assert_eq!(
            subtitle_file_name(&SubtitleChoice {
                language: "zh/CN".to_string(),
                extension: "SRT".to_string(),
                name: None,
                automatic: false,
                data: None,
                url: Some("https://example.com/sub.srt".to_string()),
            }),
            "subtitle.zh_CN.srt"
        );
    }

    #[test]
    fn titles_are_made_safe_for_windows() {
        assert_eq!(clean_title("a/b:c*d?", "id"), "a b c d");
        assert_eq!(clean_title("   ", "abc123"), "abc123");
        assert_eq!(clean_title("trailing dots...", "id"), "trailing dots");
        assert_eq!(clean_title("", ""), "未命名视频");
    }

    #[test]
    fn reserved_device_names_get_a_prefix() {
        assert_eq!(clean_title("CON", "id"), "_CON");
        assert_eq!(clean_title("nul", "id"), "_nul");
        // 带扩展名同样会被系统当设备，前缀后保留完整标题。
        assert_eq!(clean_title("NUL.txt", "id"), "_NUL.txt");
        assert_eq!(clean_title("COM1", "id"), "_COM1");
        assert_eq!(clean_title("LPT9.2024", "id"), "_LPT9.2024");
        // 只是名字里包含保留词的不受影响。
        assert_eq!(clean_title("console", "id"), "console");
        assert_eq!(clean_title("COM10", "id"), "COM10");
    }

    #[test]
    fn truncation_does_not_leave_a_trailing_dot_or_space() {
        let dotted = format!("{}..rest", "a".repeat(79));
        let cleaned = clean_title(&dotted, "id");
        assert_eq!(cleaned, "a".repeat(79));
        assert!(!cleaned.ends_with(['.', ' ']));

        let spaced = format!("{} tail", "a".repeat(79));
        assert_eq!(clean_title(&spaced, "id"), "a".repeat(79));
    }

    #[test]
    fn deep_roots_shorten_the_folder_name() {
        let root = std::env::temp_dir().join("x".repeat(110));
        std::fs::create_dir_all(&root).unwrap();
        let title = format!("{}...", "很长的标题".repeat(50));
        let name = clean_title(&title, "id");
        let folder = unique_folder(&root, &name);
        let folder_len = folder.as_os_str().to_string_lossy().len();
        assert!(folder_len <= 240, "目录路径过长：{folder_len}");
        std::fs::create_dir_all(&folder).unwrap();
        for file in [
            "video_stream.mp4",
            "audio.m4a",
            "transcript.txt",
            "summary.md",
        ] {
            let path = folder.join(file);
            std::fs::write(&path, b"x").unwrap_or_else(|error| {
                panic!(
                    "深目录下写入 {file} 失败：{error}；目录 {}",
                    folder.display()
                )
            });
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn existing_folders_get_a_numbered_sibling_atomically() {
        let root = std::env::temp_dir().join(format!(
            "video-toolbox-unique-folder-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();

        let first = unique_folder(&root, "标题");
        assert!(first.is_dir(), "unique_folder 要自己把目录建出来");
        let second = unique_folder(&root, "标题");
        assert_ne!(first, second, "同名目录必须换一个");
        assert!(second.is_dir());
        assert!(
            second
                .file_name()
                .unwrap()
                .to_string_lossy()
                .contains("(2)"),
            "第二个目录应带序号：{}",
            second.display()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn record_ids_stay_unique_within_one_millisecond() {
        let ids: std::collections::HashSet<u64> = (0..200)
            .map(|_| super::DownloadRecord::new("https://example.com/v").id)
            .collect();
        assert_eq!(ids.len(), 200, "同一毫秒内连续建记录也不能撞 id");
    }

    #[test]
    fn temp_names_carry_the_process_and_a_sequence() {
        let first = super::temp_path(std::path::Path::new(r"D:\x\downloads.json"), "json.tmp");
        let second = super::temp_path(std::path::Path::new(r"D:\x\downloads.json"), "json.tmp");
        assert_ne!(first, second);
        let text = first.to_string_lossy();
        assert!(text.contains(&std::process::id().to_string()), "{text}");
        assert!(text.ends_with(".json.tmp"), "{text}");
        assert!(
            first.parent() == second.parent(),
            "临时文件必须与目标同目录"
        );
    }

    #[test]
    fn record_folders_must_stay_inside_the_downloads_root() {
        let root = std::env::temp_dir().join(format!(
            "video-toolbox-record-folder-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let inside = root.join("标题");
        std::fs::create_dir_all(&inside).unwrap();
        let mut record = super::DownloadRecord::new("https://example.com/v");

        record.folder = inside.clone();
        assert!(super::ensure_record_folder(&record, &root).is_ok());

        record.folder = std::path::PathBuf::new();
        assert!(
            super::ensure_record_folder(&record, &root).is_err(),
            "空目录会把产物写进 CWD"
        );

        record.folder = root.parent().unwrap().join("别处");
        assert!(
            super::ensure_record_folder(&record, &root).is_err(),
            "跑出下载根目录要拒绝"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn cleaned_titles_can_actually_be_created_as_directories() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-titles-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        for title in ["CON", "NUL", "COM1", "trailing dots...", "..."] {
            let name = clean_title(title, "id");
            let folder = dir.join(&name);
            std::fs::create_dir(&folder)
                .unwrap_or_else(|error| panic!("{title:?} 清洗成 {name:?} 后建目录失败：{error}"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_records_without_cookies_still_load() {
        let text = r#"[{
            "id": 1,
            "title": "旧记录",
            "url": "https://example.com/v",
            "folder": "D:/x",
            "downloaded_at": "2025-10-17 20:31",
            "video": null,
            "audio": null,
            "transcript": null,
            "summary": null
        }]"#;
        let records: Vec<super::DownloadRecord> = serde_json::from_str(text).unwrap();
        assert_eq!(records.len(), 1);
        assert!(records[0].cookies.is_none());
    }

    #[test]
    fn records_round_trip_through_disk() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("downloads.json");

        let mut record = super::DownloadRecord::new("https://example.com/v");
        record.title = "示例".to_string();
        record.folder = dir.join("示例");
        record.audio = Some(record.folder.join("audio.m4a"));
        assert!(record.has_files());

        save_records(&path, std::slice::from_ref(&record));
        let loaded = load_records(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].title, "示例");
        assert_eq!(loaded[0].audio, record.audio);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 起一个只服务一次的本地 HTTP server，回一段预先写好的原始响应。
    fn serve_once(response: &str) -> (String, std::thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("监听本地端口");
        let url = format!("http://{}/stream.bin", listener.local_addr().unwrap());
        let response = response.to_string();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("接受连接");
            // 先把请求头读掉，再回响应；关掉 stream 就是一次干净的 TCP 断开。
            let mut request = [0u8; 4096];
            let _ = stream.read(&mut request);
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        });
        (url, server)
    }

    /// 测试用的请求头：只要字段齐全，真实 HTTP 下载不依赖 UA 的具体值。
    fn test_headers() -> yt_dlp::model::format::HttpHeaders {
        yt_dlp::model::format::HttpHeaders {
            user_agent: "video-toolbox-test".to_string(),
            accept: "*/*".to_string(),
            accept_language: String::new(),
            sec_fetch_mode: String::new(),
        }
    }

    fn block_on<T>(future: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio 运行时")
            .block_on(future)
    }

    /// 给 HTTP 下载重试循环造一份最小上下文。
    fn http_stream<'a>(
        url: &'a str,
        path: &'a std::path::Path,
        headers: &'a yt_dlp::model::format::HttpHeaders,
        control: &'a Arc<JobControl>,
        state: &'a Arc<Mutex<JobState>>,
        progress: &'a StreamProgress,
    ) -> HttpStream<'a> {
        HttpStream {
            url,
            headers,
            referer: "https://example.com/",
            path,
            control,
            state,
            progress,
            id: 0,
            label: "测试流".to_string(),
        }
    }

    /// 测试里的重试不等待：只验证「会重试」与「按 Range 续传」。
    fn test_retry(attempts: u32) -> RetryPolicy {
        RetryPolicy {
            attempts,
            base_delay: Duration::ZERO,
            max_delay: Duration::ZERO,
        }
    }

    fn download_http(stream: &HttpStream<'_>, attempts: u32) -> Result<u64, HttpDownloadError> {
        block_on(super::download_http_with_retries(
            stream,
            test_retry(attempts),
        ))
    }

    #[test]
    fn a_short_stream_fails_and_leaves_no_partial_file() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-short-stream-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("video_stream.mp4");
        let (url, server) = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n0123456789",
        );
        let headers = test_headers();
        let control = Arc::new(JobControl::new());
        let state = Arc::new(Mutex::new(JobState::default()));
        let progress = StreamProgress::default();
        let stream = http_stream(&url, &path, &headers, &control, &state, &progress);

        let result = download_http(&stream, 1);
        assert!(
            matches!(result, Err(HttpDownloadError::Failed(_))),
            "提前断流不能算成功"
        );
        assert!(!path.exists(), "最终失败不能留下目标文件");
        assert!(!super::part_path(&path).exists(), "最终失败要清掉 .part");

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_complete_stream_still_downloads() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-complete-stream-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("video_stream.mp4");
        let (url, server) = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789",
        );
        let headers = test_headers();
        let control = Arc::new(JobControl::new());
        let state = Arc::new(Mutex::new(JobState::default()));
        let progress = StreamProgress::default();
        let stream = http_stream(&url, &path, &headers, &control, &state, &progress);

        let bytes = download_http(&stream, 1).expect("完整响应应当成功");
        assert_eq!(bytes, 10);
        assert_eq!(std::fs::read(&path).unwrap(), b"0123456789");
        assert!(!super::part_path(&path).exists(), ".part 应当改名走");

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn media_magic_check_accepts_containers_and_rejects_text() {
        assert!(super::media_magic_matches(b"\0\0\0\x18ftypmp42"));
        assert!(super::media_magic_matches(&[0x1a, 0x45, 0xdf, 0xa3, 0x01]));
        assert!(super::media_magic_matches(b"ID3\x04\0\0"));
        assert!(super::media_magic_matches(b"OggS\0\x02"));
        assert!(!super::media_magic_matches(b"<html>"));
        assert!(super::looks_like_text(
            b"  
<!DOCTYPE html>"
        ));
        assert!(super::looks_like_text(b"{\"error\":\"denied\"}"));
        assert!(!super::looks_like_text(b"\0\0\0\x18ftyp"));
    }

    #[test]
    fn media_validation_rejects_empty_and_text_files() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-media-verify-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let empty = dir.join("empty.mp4");
        std::fs::write(&empty, b"").unwrap();
        assert!(
            super::validate_media_file(&empty)
                .unwrap_err()
                .contains("空文件"),
            "空文件必须判失败"
        );

        let html = dir.join("page.mp4");
        std::fs::write(&html, b"<html>403</html>").unwrap();
        assert!(
            super::validate_media_file(&html).is_err(),
            "HTML 不能算媒体"
        );

        let mp4 = dir.join("ok.mp4");
        std::fs::write(&mp4, b"\0\0\0\x18ftypmp42").unwrap();
        assert!(super::validate_media_file(&mp4).is_ok());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_html_error_page_is_not_a_successful_download() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-html-stream-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("video_stream.mp4");
        let body = "<html>access denied</html>";
        let (url, server) = serve_once(&format!(
            "HTTP/1.1 200 OK
Content-Type: text/html
Content-Length: {}
Connection: close

{body}",
            body.len()
        ));
        let headers = test_headers();
        let control = Arc::new(JobControl::new());
        let state = Arc::new(Mutex::new(JobState::default()));
        let progress = StreamProgress::default();
        let stream = http_stream(&url, &path, &headers, &control, &state, &progress);

        match download_http(&stream, 1) {
            Err(HttpDownloadError::Failed(FetchFailure::Message(message))) => assert!(
                message.contains("网页") || message.contains("文本"),
                "错误里应说明是网页：{message}"
            ),
            other => panic!("200 + HTML 不能算成功：{other:?}"),
        }
        assert!(!path.exists(), "HTML 错误页不能留下成品");
        assert!(!super::part_path(&path).exists(), "失败后不能留下 .part");

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_body_is_not_a_successful_download() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-empty-stream-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("audio.m4a");
        let (url, server) = serve_once(
            "HTTP/1.1 200 OK
Content-Length: 0
Connection: close

",
        );
        let headers = test_headers();
        let control = Arc::new(JobControl::new());
        let state = Arc::new(Mutex::new(JobState::default()));
        let progress = StreamProgress::default();
        let stream = http_stream(&url, &path, &headers, &control, &state, &progress);

        match download_http(&stream, 1) {
            Err(HttpDownloadError::Failed(FetchFailure::Message(message))) => {
                assert!(
                    message.contains("空文件"),
                    "错误里应说明是空文件：{message}"
                );
            }
            other => panic!("空响应体不能算成功：{other:?}"),
        }
        assert!(!path.exists());
        assert!(!super::part_path(&path).exists());

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// yt-dlp 的 URL 必须排在 `--` 之后：旧记录里的怪链接不能被当成选项。
    #[test]
    #[cfg(windows)]
    fn ytdlp_arguments_put_the_url_after_a_double_dash() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-ytdlp-args-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("args.txt");
        let exe = dir.join("fake-yt-dlp.cmd");
        std::fs::write(
            &exe,
            format!(
                "@echo off
echo %* > \"{}\"
exit /b 1
",
                log.display()
            ),
        )
        .unwrap();

        let url = "https://example.com/v?token=secret";
        let result = block_on(super::fetch_video_ytdlp(&exe, url, None, None));
        assert!(result.is_err(), "这个假 yt-dlp 只会失败");

        // cmd 的 `%*` 会把带特殊字符的参数原样带引号，比较前先去掉。
        let args = std::fs::read_to_string(&log).unwrap().replace('"', "");
        assert!(
            args.contains(&format!("-- {url}")),
            "URL 必须排在 -- 之后：{args}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(windows)]
    fn a_fake_ytdlp_reports_its_version() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-ytdlp-version-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("fake-yt-dlp.cmd");
        std::fs::write(&exe, "@echo off\r\necho 2026.10.23\r\nexit /b 0\r\n").unwrap();

        let version = block_on(super::read_ytdlp_version(&exe)).expect("读取版本");
        assert_eq!(version, "2026.10.23");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_broken_stream_resumes_from_the_part_file() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-resume-stream-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("video_stream.mp4");

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("监听本地端口");
        let url = format!("http://{}/stream.bin", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            // 第一次：声明 100 字节，只发 40 字节就断开，客户端应当留下 .part。
            let (mut first, _) = listener.accept().expect("第一次连接");
            let mut request = [0u8; 4096];
            let _ = first.read(&mut request);
            let _ = first
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n");
            let _ = first.write_all(&[b'a'; 40]);
            drop(first);

            // 第二次：检查 Range，再从 40 继续发 60 字节。
            let (mut second, _) = listener.accept().expect("第二次连接");
            let mut request = [0u8; 4096];
            let read = second.read(&mut request).expect("读取请求");
            let request = String::from_utf8_lossy(&request[..read]).to_ascii_lowercase();
            assert!(
                request.contains("range: bytes=40-"),
                "第二次请求应当从 40 续传：{request}"
            );
            let _ = second.write_all(
                b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 40-99/100\r\nContent-Length: 60\r\nConnection: close\r\n\r\n",
            );
            let _ = second.write_all(&[b'b'; 60]);
        });

        let headers = test_headers();
        let control = Arc::new(JobControl::new());
        let state = Arc::new(Mutex::new(JobState::default()));
        let progress = StreamProgress::default();
        let stream = http_stream(&url, &path, &headers, &control, &state, &progress);

        let bytes = download_http(&stream, 3).expect("续传后应当成功");
        assert_eq!(bytes, 100);
        let content = std::fs::read(&path).unwrap();
        assert_eq!(content.len(), 100);
        assert_eq!(&content[..40], &[b'a'; 40]);
        assert_eq!(&content[40..], &[b'b'; 60]);
        assert!(!super::part_path(&path).exists(), ".part 应当改名走");

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_download_cleanup_keeps_only_recorded_files() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-cleanup-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let folder = dir.join("示例视频");
        std::fs::create_dir_all(&folder).unwrap();
        let audio = folder.join("audio.m4a");
        std::fs::write(&audio, b"audio").unwrap();
        for name in ["video.mp4", "video_stream.mp4", "muxed.mp4"] {
            std::fs::write(folder.join(name), b"partial").unwrap();
        }

        let mut record = super::DownloadRecord::new("https://example.com/v");
        record.folder = folder.clone();
        record.audio = Some(audio.clone());
        cleanup_partial_download(&record);

        // 转写失败时音频是产物，保留；合成到一半的文件与中间流全部清掉。
        assert!(audio.is_file(), "记录里的音频必须保留");
        for name in ["video.mp4", "video_stream.mp4", "muxed.mp4"] {
            assert!(!folder.join(name).exists(), "{name} 是中间件，应当清掉");
        }
        assert!(folder.is_dir(), "还有产物时目录不能删");

        // 连音频也没写进记录时，目录清空后应当一起删掉。
        record.audio = None;
        cleanup_partial_download(&record);
        assert!(!folder.exists(), "空目录应当删掉");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_array_records_still_load_and_upgrade_on_save() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-legacy-records-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("downloads.json");
        let mut record = super::DownloadRecord::new("https://example.com/old");
        record.title = "旧版数组".to_string();
        // 老版本直接存裸数组。
        std::fs::write(
            &path,
            serde_json::to_string_pretty(std::slice::from_ref(&record)).unwrap(),
        )
        .unwrap();

        let loaded = load_records(&path);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].title, "旧版数组");

        save_records(&path, &loaded);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"version\": 1"));
        assert!(text.contains("\"records\""));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_newer_records_version_is_not_downgraded_on_save() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-newer-records-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("downloads.json");

        let mut record = super::DownloadRecord::new("https://example.com/future");
        record.title = "新版本记录".to_string();
        let text = format!(
            r#"{{"version":99,"records":[{}],"future_field":true}}"#,
            serde_json::to_string(&record).unwrap()
        );
        std::fs::write(&path, text).unwrap();

        let loaded = load_records(&path);
        assert_eq!(loaded.len(), 1, "更高版本里的已知字段仍要读出来");
        assert_eq!(loaded[0].title, "新版本记录");

        // 写回时保留 99：降级成 1 会让新版本程序认不出这份文件。
        save_records(&path, &loaded);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"version\": 99"), "版本号不能被降级：{text}");
        assert!(
            !text.contains("\"version\": 1,"),
            "版本号不能被降级：{text}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_record_with_only_a_transcript_still_counts_as_downloaded() {
        let mut record = super::DownloadRecord::new("https://example.com/v");
        assert!(!record.has_files(), "空记录不算有效下载");
        record.transcript = Some(std::path::PathBuf::from("C:/videos/transcript.txt"));
        assert!(record.has_files(), "只剩转写文件时记录仍应保留");
    }

    #[test]
    fn presence_is_cached_on_load_and_refreshed_on_demand() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-presence-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("video.mp4");
        let audio = dir.join("audio.m4a");
        std::fs::write(&video, b"v").unwrap();
        std::fs::write(&audio, b"a").unwrap();
        let path = dir.join("downloads.json");

        let mut record = super::DownloadRecord::new("https://example.com/v");
        record.folder = dir.clone();
        record.video = Some(video.clone());
        record.audio = Some(audio);
        save_records(&path, std::slice::from_ref(&record));

        let mut loaded = load_records(&path);
        assert_eq!(
            loaded[0].present,
            [true, true, false, false],
            "载入时算一次存在性"
        );

        std::fs::remove_file(&video).unwrap();
        loaded[0].refresh_presence();
        assert_eq!(
            loaded[0].present,
            [false, true, false, false],
            "文件消失后缓存要能刷新"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn records_only_keep_files_that_exist_on_disk() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-prune-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let video = dir.join("video.mp4");
        std::fs::write(&video, b"video").unwrap();

        let mut record = super::DownloadRecord::new("https://example.com/v");
        record.video = Some(video.clone());
        record.audio = Some(dir.join("audio.m4a"));
        record.transcript = Some(dir.join("transcript.txt"));
        record.summary = Some(dir.join("summary.md"));
        record.prune_missing_files();

        assert_eq!(record.video.as_deref(), Some(video.as_path()));
        assert!(record.audio.is_none(), "不存在的音频不能留在记录里");
        assert!(record.transcript.is_none());
        assert!(record.summary.is_none());
        assert!(record.has_files(), "真实存在的视频仍应让记录有效");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn text_writes_replace_the_old_file_and_clean_up_the_temp() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-atomic-text-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("transcript.txt");
        std::fs::write(&path, "old").unwrap();

        super::write_text_atomic(&path, "new")
            .await
            .expect("写入应当成功");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert!(no_temp_files(&dir), "临时文件不能残留");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn temp_files_are_removed_when_the_guard_drops() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-temp-guard-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("audio.download.m4a");
        std::fs::write(&path, b"partial").unwrap();
        {
            let _guard = super::TempFile::new(path.clone());
        }
        assert!(!path.exists(), "离开作用域后临时文件应当删掉");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_truncated_records_file_is_backed_up_and_salvaged() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-corrupt-records-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("downloads.json");

        let mut first = super::DownloadRecord::new("https://example.com/1");
        first.title = "第一条".to_string();
        let mut second = super::DownloadRecord::new("https://example.com/2");
        second.title = "第二条".to_string();
        // 第三条只写了个开头：整份数组解析失败，但前两条是完整的。
        let text = format!(
            "[{},{},{{\"id\":3",
            serde_json::to_string(&first).unwrap(),
            serde_json::to_string(&second).unwrap()
        );
        std::fs::write(&path, text).unwrap();

        let loaded = load_records(&path);
        assert_eq!(loaded.len(), 2, "完整的两条应当救回来");
        assert_eq!(loaded[0].title, "第一条");
        assert_eq!(loaded[1].title, "第二条");

        // 坏文件留档，原路径换成可解析的抢救结果，临时文件不残留。
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.starts_with("downloads.corrupt-"))
            .collect();
        assert_eq!(backups.len(), 1, "坏文件应当留档一次");
        let repaired = std::fs::read_to_string(&path).unwrap();
        assert!(
            repaired.contains("\"version\": 1"),
            "抢救后应写成带版本的格式"
        );
        let records = super::load_records(&path);
        assert_eq!(records.len(), 2);
        assert!(no_temp_files(&dir), "临时文件不能残留");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 留档失败时不能写回：原文件是用户唯一的一份，抢救结果只留在内存里。
    #[test]
    #[cfg(windows)]
    fn a_locked_corrupt_records_file_is_not_overwritten() {
        use std::os::windows::fs::OpenOptionsExt as _;

        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-locked-records-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("downloads.json");

        let mut first = super::DownloadRecord::new("https://example.com/1");
        first.title = "第一条".to_string();
        // 第二条只写了个开头：整份解析失败，第一条可以抢救出来。
        let text = format!("[{},{{\"id\":2", serde_json::to_string(&first).unwrap());
        std::fs::write(&path, &text).unwrap();
        let parse_error = match serde_json::from_str::<super::RecordsFile>(&text) {
            Ok(_) => panic!("这份文本不该解析成功"),
            Err(error) => error,
        };

        // 只共享读、不共享删除：留档改名与写回替换都会失败。
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1)
            .open(&path)
            .unwrap();
        let recovery = super::recover_corrupt_records(&path, &text, &parse_error);
        drop(lock);

        assert_eq!(recovery.records.len(), 1, "第一条应当被抢救出来");
        assert!(!recovery.written, "留档失败时不能再写回原路径");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            text,
            "原件必须一字未改"
        );
        assert!(no_temp_files(&dir), "临时文件不能残留");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_403_stream_is_reported_without_leaving_a_file() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-403-stream-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("audio.m4a");
        let (url, server) =
            serve_once("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let headers = test_headers();
        let control = Arc::new(JobControl::new());
        let state = Arc::new(Mutex::new(JobState::default()));
        let progress = StreamProgress::default();
        let stream = http_stream(&url, &path, &headers, &control, &state, &progress);

        match download_http(&stream, 1) {
            Err(HttpDownloadError::Failed(FetchFailure::Status { code: 403, .. })) => {}
            other => panic!("403 应当原样报回状态码，实际为 {other:?}"),
        }
        assert!(!path.exists(), "403 之后不能留下文件");
        assert!(!super::part_path(&path).exists(), "403 之后不能留下 .part");

        server.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 下载 → 合流 → 记录的最小链路，全部用本地假服务与假 ffmpeg 跑完。
    ///
    /// 不碰网络、不依赖真实 ffmpeg：HTTP 由 `TcpListener` 回固定字节，
    /// 合流交给一个「把最后一个参数当输出文件创建出来」的 `.cmd` 替身。
    #[test]
    fn a_fake_ffmpeg_merges_streams_and_the_record_round_trips() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-fake-chain-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        // 假 ffmpeg：忽略所有参数，只把最后一个参数当成输出文件创建出来。
        let ffmpeg = dir.join("fake-ffmpeg.cmd");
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
        // 构建下载器只需要两个路径存在；取元数据在这次测试里用不到。
        let ytdlp = dir.join("fake-yt-dlp.cmd");
        std::fs::write(&ytdlp, "@echo off\r\nexit /b 0\r\n").unwrap();

        // 两路流各起一个只服务一次的本地 HTTP server。
        let video_bytes = "fake-video-bytes";
        let audio_bytes = "fake-audio-bytes";
        let (video_url, video_server) = serve_once(&format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{video_bytes}",
            video_bytes.len()
        ));
        let (audio_url, audio_server) = serve_once(&format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{audio_bytes}",
            audio_bytes.len()
        ));
        let video_path = dir.join("video_stream.mp4");
        let audio_path = dir.join("audio.m4a");
        let headers = test_headers();
        let control = Arc::new(JobControl::new());
        let state = Arc::new(Mutex::new(JobState::default()));
        let progress = StreamProgress::default();
        let video_stream = http_stream(
            &video_url,
            &video_path,
            &headers,
            &control,
            &state,
            &progress,
        );
        let audio_stream = http_stream(
            &audio_url,
            &audio_path,
            &headers,
            &control,
            &state,
            &progress,
        );
        download_http(&video_stream, 1).expect("视频流下载");
        download_http(&audio_stream, 1).expect("音频流下载");
        video_server.join().unwrap();
        audio_server.join().unwrap();
        assert_eq!(std::fs::read(&video_path).unwrap(), video_bytes.as_bytes());
        assert_eq!(std::fs::read(&audio_path).unwrap(), audio_bytes.as_bytes());

        // 合流用假 ffmpeg 跑真实的 crate 调用链，最后把记录写盘再读回。
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio 运行时");
        let output = dir.join("video.mp4");
        runtime.block_on(async {
            let downloader = yt_dlp::Downloader::builder(
                yt_dlp::client::deps::Libraries::new(ytdlp.clone(), ffmpeg.clone()),
                dir.clone(),
            )
            .build()
            .await
            .expect("构建下载器");
            let merged = downloader
                .combine_audio_and_video_to_path(&audio_path, &video_path, &output)
                .await
                .expect("假 ffmpeg 应当能合成");
            assert_eq!(merged, output);
            assert!(output.is_file(), "合流产物应当存在");
        });

        let mut record = super::DownloadRecord::new("https://example.com/fake");
        record.title = "假服务集成测试".to_string();
        record.folder = dir.clone();
        record.video = Some(output.clone());
        record.audio = Some(audio_path.clone());
        record.prune_missing_files();
        assert!(record.has_files());

        let index = dir.join("downloads.json");
        super::save_records(&index, std::slice::from_ref(&record));
        let loaded = super::load_records(&index);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].video.as_deref(), Some(output.as_path()));
        assert_eq!(loaded[0].audio.as_deref(), Some(audio_path.as_path()));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 假 yt-dlp 吐一份最小元数据、假 ffmpeg 在合流时失败：已经下完的 `audio.m4a`
    /// 必须同时留在磁盘与记录里，不能因为后面一步失败被清理掉。
    #[test]
    #[cfg(windows)]
    fn a_failed_merge_keeps_the_completed_audio() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-failed-merge-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();

        let video_bytes = "fake-video-bytes";
        let audio_bytes = "fake-audio-bytes";
        let (video_url, video_server) = serve_once(&format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{video_bytes}",
            video_bytes.len()
        ));
        let (audio_url, audio_server) = serve_once(&format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{audio_bytes}",
            audio_bytes.len()
        ));

        // 最小可解析的 yt-dlp 输出：video 只带视频编码、audio 只带音频编码。
        let json = format!(
            concat!(
                "{{\"id\":\"fake\",\"title\":\"failed merge topic\",",
                "\"webpage_url\":\"https://www.bilibili.com/video/BV1fake\",\"formats\":[",
                "{{\"format\":\"137 - video\",\"format_id\":\"137\",\"url\":\"{video_url}\",",
                "\"ext\":\"mp4\",\"vcodec\":\"avc1\",\"acodec\":\"none\",",
                "\"http_headers\":{{\"User-Agent\":\"video-toolbox-test\",\"Accept\":\"*/*\"}}}},",
                "{{\"format\":\"140 - audio\",\"format_id\":\"140\",\"url\":\"{audio_url}\",",
                "\"ext\":\"m4a\",\"vcodec\":\"none\",\"acodec\":\"mp4a\",",
                "\"http_headers\":{{\"User-Agent\":\"video-toolbox-test\",\"Accept\":\"*/*\"}}}}",
                "]}}"
            ),
            video_url = video_url,
            audio_url = audio_url,
        );
        let ytdlp = dir.join("fake-yt-dlp.cmd");
        std::fs::write(
            &ytdlp,
            format!(
                concat!(
                    "@echo off\r\n",
                    "if \"%1\"==\"--version\" (\r\n",
                    "  echo 2026.10.23\r\n",
                    "  exit /b 0\r\n",
                    ")\r\n",
                    "echo {json}\r\n",
                    "exit /b 0\r\n",
                ),
                json = json,
            ),
        )
        .unwrap();
        // 合流永远失败：这是 P0-2 要覆盖的「音频已完成、视频未完成」现场。
        let ffmpeg = dir.join("fake-ffmpeg.cmd");
        std::fs::write(&ffmpeg, "@echo off\r\nexit /b 1\r\n").unwrap();

        let request = super::JobRequest {
            task: super::JobTask::Download {
                url: "https://www.bilibili.com/video/BV1fake".to_string(),
                cookies: None,
                action: DownloadAction::VideoOnly,
                quality: DownloadQuality::Best,
                subtitle_mode: super::SubtitleMode::Ignore,
                subtitle: None,
            },
            downloads_dir: dir.join("downloads"),
            bin_dir: dir.join("bin"),
            ffmpeg: Some(ffmpeg),
            ffprobe: None,
            ytdlp: Some(ytdlp),
            node: None,
            whisper_exe: dir.join("unused.exe"),
            whisper: crate::config::WhisperConfig::default(),
            ai: crate::config::AiConfig::default(),
            whisper_service: std::sync::Arc::new(crate::whisper::WhisperService::new()),
        };
        let state = Arc::new(Mutex::new(JobState::default()));
        let control = Arc::new(JobControl::new());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio 运行时");
        let outcome = runtime.block_on(super::execute(request, &state, &control));

        video_server.join().unwrap();
        audio_server.join().unwrap();

        let error = outcome.error.expect("合流失败必须报错");
        assert!(error.contains("合成视频失败"), "{error}");
        let record = outcome.record.expect("已下完的音频应当留在记录里");
        let folder = record.folder.clone();
        let audio = record.audio.expect("音频路径");
        assert!(
            audio.is_file(),
            "失败清理不能删掉已下完的音频：{}",
            audio.display()
        );
        assert_eq!(std::fs::read(&audio).unwrap(), audio_bytes.as_bytes());
        assert!(record.video.is_none(), "合流失败不能记成有视频");
        assert!(
            !folder.join("video_stream.mp4").exists(),
            "纯视频中间流不是成品，应当清掉"
        );
        assert!(
            !folder.join("video.mp4").exists(),
            "半成品视频不能留在目录里"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 假 yt-dlp：`--version` 报一个版本，其余情况输出最小元数据。
    #[cfg(windows)]
    fn fake_ytdlp(
        dir: &std::path::Path,
        video_url: Option<&str>,
        audio_url: Option<&str>,
    ) -> std::path::PathBuf {
        let mut formats = Vec::new();
        if let Some(url) = video_url {
            formats.push(format!(
                "{{\"format\":\"137 - video\",\"format_id\":\"137\",\"url\":\"{url}\",\"ext\":\"mp4\",\"vcodec\":\"avc1\",\"acodec\":\"none\",\"http_headers\":{{\"User-Agent\":\"video-toolbox-test\",\"Accept\":\"*/*\"}}}}"
            ));
        }
        if let Some(url) = audio_url {
            formats.push(format!(
                "{{\"format\":\"140 - audio\",\"format_id\":\"140\",\"url\":\"{url}\",\"ext\":\"m4a\",\"vcodec\":\"none\",\"acodec\":\"mp4a\",\"http_headers\":{{\"User-Agent\":\"video-toolbox-test\",\"Accept\":\"*/*\"}}}}"
            ));
        }
        let json = format!(
            "{{\"id\":\"fake\",\"title\":\"fake redownload\",\"webpage_url\":\"https://www.bilibili.com/video/BV1fake\",\"formats\":[{}]}}",
            formats.join(",")
        );
        let exe = dir.join("fake-yt-dlp.cmd");
        std::fs::write(
            &exe,
            format!(
                "@echo off\nif \"%1\"==\"--version\" (\n  echo 2026.10.23\n  exit /b 0\n)\necho {json}\nexit /b 0\n"
            ),
        )
        .unwrap();
        exe
    }

    /// 假 ffmpeg：忽略参数，只把最后一个参数 (输出路径) 创建出来。
    #[cfg(windows)]
    fn fake_ffmpeg_creating_output(dir: &std::path::Path) -> std::path::PathBuf {
        let exe = dir.join("fake-ffmpeg.cmd");
        std::fs::write(
            &exe,
            "@echo off\nsetlocal enabledelayedexpansion\nset \"LAST=\"\nfor %%A in (%*) do set \"LAST=%%~A\"\nif not \"!LAST!\"==\"\" copy /y NUL \"!LAST!\" >nul\nexit /b 0\n",
        )
        .unwrap();
        exe
    }

    #[test]
    #[cfg(windows)]
    fn a_fake_redownload_writes_the_audio_back_into_the_record() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-fake-redownload-audio-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let folder = dir.join("downloads").join("record");
        std::fs::create_dir_all(&folder).unwrap();
        let audio_bytes = "fake-audio-bytes";
        let (audio_url, server) = serve_once(&format!(
            "HTTP/1.1 200 OK\nContent-Length: {}\nConnection: close\n\n{audio_bytes}",
            audio_bytes.len()
        ));
        let ytdlp = fake_ytdlp(&dir, None, Some(&audio_url));
        let ffmpeg = dir.join("unused-ffmpeg.cmd");
        std::fs::write(&ffmpeg, "@echo off\nexit /b 0\n").unwrap();

        let mut record = super::DownloadRecord::new("https://www.bilibili.com/video/BV1fake");
        record.title = "补下音频".to_string();
        record.folder = folder.clone();
        let id = record.id;

        let request = super::JobRequest {
            task: super::JobTask::RedownloadAudio {
                record: record.clone(),
            },
            downloads_dir: dir.join("downloads"),
            bin_dir: dir.join("bin"),
            ffmpeg: Some(ffmpeg),
            ffprobe: None,
            ytdlp: Some(ytdlp),
            node: None,
            whisper_exe: dir.join("unused.exe"),
            whisper: crate::config::WhisperConfig::default(),
            ai: crate::config::AiConfig::default(),
            whisper_service: std::sync::Arc::new(crate::whisper::WhisperService::new()),
        };
        let state = Arc::new(Mutex::new(JobState::default()));
        let control = Arc::new(JobControl::new());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio 运行时");
        let outcome = runtime.block_on(super::execute(request, &state, &control));
        assert!(outcome.error.is_none(), "错误：{:?}", outcome.error);
        server.join().unwrap();
        let updated = outcome.record.expect("更新后的记录");
        assert_eq!(updated.id, id, "补下不能换记录 id");
        let audio = updated.audio.expect("音频路径");
        assert!(audio.starts_with(&folder), "音频要写回记录目录");
        assert!(audio.is_file());
        assert_eq!(std::fs::read(&audio).unwrap(), audio_bytes.as_bytes());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(windows)]
    fn a_fake_redownload_replaces_the_old_video_container() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-fake-redownload-video-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let folder = dir.join("downloads").join("record");
        std::fs::create_dir_all(&folder).unwrap();
        let old_video = folder.join("video.webm");
        std::fs::write(&old_video, b"old container").unwrap();

        let video_bytes = "fake-video-bytes";
        let audio_bytes = "fake-audio-bytes";
        let (video_url, video_server) = serve_once(&format!(
            "HTTP/1.1 200 OK\nContent-Length: {}\nConnection: close\n\n{video_bytes}",
            video_bytes.len()
        ));
        let (audio_url, audio_server) = serve_once(&format!(
            "HTTP/1.1 200 OK\nContent-Length: {}\nConnection: close\n\n{audio_bytes}",
            audio_bytes.len()
        ));
        let ytdlp = fake_ytdlp(&dir, Some(&video_url), Some(&audio_url));
        let ffmpeg = fake_ffmpeg_creating_output(&dir);

        let mut record = super::DownloadRecord::new("https://www.bilibili.com/video/BV1fake");
        record.title = "补下视频".to_string();
        record.folder = folder.clone();
        record.video = Some(old_video.clone());
        let id = record.id;

        let request = super::JobRequest {
            task: super::JobTask::RedownloadVideo {
                record: record.clone(),
            },
            downloads_dir: dir.join("downloads"),
            bin_dir: dir.join("bin"),
            ffmpeg: Some(ffmpeg),
            ffprobe: None,
            ytdlp: Some(ytdlp),
            node: None,
            whisper_exe: dir.join("unused.exe"),
            whisper: crate::config::WhisperConfig::default(),
            ai: crate::config::AiConfig::default(),
            whisper_service: std::sync::Arc::new(crate::whisper::WhisperService::new()),
        };
        let state = Arc::new(Mutex::new(JobState::default()));
        let control = Arc::new(JobControl::new());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio 运行时");
        let outcome = runtime.block_on(super::execute(request, &state, &control));
        assert!(outcome.error.is_none(), "错误：{:?}", outcome.error);
        video_server.join().unwrap();
        audio_server.join().unwrap();
        let updated = outcome.record.expect("更新后的记录");
        assert_eq!(updated.id, id);
        let video = updated.video.expect("视频路径");
        assert_eq!(video, folder.join("video.mp4"));
        assert!(video.is_file());
        assert!(!old_video.exists(), "换了容器扩展名后旧文件要删掉");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 跑一次任务并等它结束，超时就 panic。
    fn run_job(request: super::JobRequest) -> super::JobOutcome {
        let state = std::sync::Arc::new(std::sync::Mutex::new(super::JobState::default()));
        let control = std::sync::Arc::new(super::JobControl::new());
        super::spawn_job(request, state.clone(), control);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
        loop {
            std::thread::sleep(std::time::Duration::from_millis(500));
            if state.lock().unwrap().result.is_some() {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "任务超时");
        }
        state.lock().unwrap().result.take().expect("任务结果")
    }

    /// 端到端测试的请求：工具一律自动检测，cookies 由调用方决定。
    fn e2e_request(dir: &std::path::Path, task: super::JobTask) -> super::JobRequest {
        super::JobRequest {
            task,
            downloads_dir: dir.join("downloads"),
            bin_dir: dir.join("bin"),
            ffmpeg: None,
            ffprobe: crate::tools::detect(crate::tools::Tool::Ffprobe),
            ytdlp: None,
            node: crate::tools::detect(crate::tools::Tool::Node),
            // 需要转写的用例才用得上；不需要时给一个占位路径。
            whisper_exe: crate::tools::detect(crate::tools::Tool::Whisper)
                .unwrap_or_else(|| std::path::PathBuf::from("unused.exe")),
            whisper: crate::config::WhisperConfig::default(),
            ai: crate::config::AiConfig::default(),
            whisper_service: std::sync::Arc::new(crate::whisper::WhisperService::new()),
        }
    }

    fn read_http_request(stream: &mut std::net::TcpStream) {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        while let Ok(read) = stream.read(&mut chunk) {
            if read == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..read]);
            let Some(head_end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") else {
                continue;
            };
            let header = String::from_utf8_lossy(&buffer[..head_end]);
            let lower = header.to_ascii_lowercase();
            if let Some(length) = header.lines().find_map(|line| {
                line.split_once(':').and_then(|(name, value)| {
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
            }) && buffer.len() >= head_end + 4 + length
            {
                break;
            }
            if lower.contains("transfer-encoding: chunked")
                && buffer.windows(5).any(|window| window == b"0\r\n\r\n")
            {
                break;
            }
        }
    }

    /// 真联网的端到端检查：自己装 yt-dlp/ffmpeg，抓一个视频的音频，最后落一条记录。
    ///
    /// 默认忽略；要跑就把地址放进 `VIDEO_TOOLBOX_TEST_URL`，再执行
    /// `cargo test -- --ignored a_real`。YouTube 这类需要登录的站点再给一个
    /// `VIDEO_TOOLBOX_TEST_COOKIES` (cookies.txt 的路径)。产物留在临时目录里便于核对。
    #[test]
    #[ignore = "需要联网，且要设置 VIDEO_TOOLBOX_TEST_URL"]
    fn a_real_download_produces_a_record() {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("off")),
            )
            .try_init();
        let url = std::env::var("VIDEO_TOOLBOX_TEST_URL").expect("设置 VIDEO_TOOLBOX_TEST_URL");
        let action = match std::env::var("VIDEO_TOOLBOX_TEST_ACTION").as_deref() {
            Ok("video") => super::DownloadAction::VideoOnly,
            Ok("summary") => super::DownloadAction::AudioWithSummary,
            _ => super::DownloadAction::AudioOnly,
        };
        // cookies 可选：不带 cookies 时 YouTube 现在多半直接拒绝取元数据。
        let cookies = std::env::var("VIDEO_TOOLBOX_TEST_COOKIES")
            .ok()
            .map(std::path::PathBuf::from);
        let dir = std::env::temp_dir().join("video-toolbox-e2e");
        // 联网用例失败时只剩一句断言，把运行日志一并留在临时目录里备查。
        crate::logger::init(&dir);
        let request = e2e_request(
            &dir,
            super::JobTask::Download {
                url,
                cookies,
                action,
                quality: super::DownloadQuality::Best,
                subtitle_mode: super::SubtitleMode::Ignore,
                subtitle: None,
            },
        );
        let outcome = run_job(request);
        assert!(outcome.error.is_none(), "错误：{:?}", outcome.error);
        let record = outcome.record.expect("下载记录");
        if action.wants_video() {
            let video = record.video.expect("视频路径");
            assert!(video.is_file(), "视频不存在：{}", video.display());
        } else {
            let audio = record.audio.expect("音频路径");
            assert!(audio.is_file(), "音频不存在：{}", audio.display());
        }
    }

    /// 真联网检查：检测在线字幕 → 选中中文字幕 → 下载音频并用字幕代替 Whisper。
    #[test]
    #[ignore = "需要联网，且要设置 VIDEO_TOOLBOX_TEST_URL"]
    fn a_real_download_uses_the_selected_online_subtitle() {
        let url = std::env::var("VIDEO_TOOLBOX_TEST_URL").expect("设置 VIDEO_TOOLBOX_TEST_URL");
        let cookies = std::env::var("VIDEO_TOOLBOX_TEST_COOKIES")
            .ok()
            .map(std::path::PathBuf::from);
        let dir = std::env::temp_dir().join("video-toolbox-e2e-online-subtitle");
        let _ = std::fs::remove_dir_all(&dir);
        crate::logger::init(&dir);

        let receiver = super::spawn_subtitle_detection(SubtitleDetectRequest {
            url: url.clone(),
            cookies: cookies.clone(),
            bin_dir: dir.join("bin"),
            ytdlp: crate::tools::detect(crate::tools::Tool::Ytdlp),
            node: crate::tools::detect(crate::tools::Tool::Node),
            preferred_language: "auto".to_string(),
        });
        let detection = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(receiver)
            .unwrap()
            .expect("检测在线字幕");
        let choice = detection
            .choices
            .iter()
            .find(|choice| choice.language.starts_with("zh"))
            .cloned()
            .expect("应检测到中文字幕");
        assert!(choice.data.is_some() || choice.url.is_some());

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_http_request(&mut stream);
            let body = "{\"choices\":[{\"message\":{\"content\":\"## 总结\\n\\n测试总结\"}}]}";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
        });

        let mut request = e2e_request(
            &dir,
            super::JobTask::Download {
                url,
                cookies,
                action: super::DownloadAction::AudioWithSummary,
                quality: super::DownloadQuality::Best,
                subtitle_mode: super::SubtitleMode::UseForTranscript,
                subtitle: Some(choice),
            },
        );
        request.ai = crate::config::AiConfig {
            base_url: format!("http://{address}"),
            api_key: "test-key".to_string(),
            ..Default::default()
        };
        request.whisper_exe = std::path::PathBuf::from("whisper-must-not-run.exe");
        let outcome = run_job(request);
        server.join().unwrap();
        assert!(outcome.error.is_none(), "错误：{:?}", outcome.error);
        let record = outcome.record.expect("下载记录");
        let folder = record.folder.clone();
        let audio = record.audio.expect("音频路径");
        assert!(audio.is_file());
        let transcript = record.transcript.expect("转写路径");
        let text = std::fs::read_to_string(&transcript).unwrap();
        assert!(
            text.contains("会计") || text.contains("字幕"),
            "字幕转写应包含中文文本：{text:.80}"
        );
        let summary = record.summary.expect("总结路径");
        assert!(summary.is_file());
        assert!(
            std::fs::read_dir(&folder)
                .unwrap()
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().starts_with("subtitle.")),
            "原始字幕文件应保存在下载目录"
        );
    }

    /// 真联网检查「重新下载音频」：只补音频，写回记录原来的目录，id 不变。
    ///
    /// 跑法同上，把过滤词换成 `a_real`。
    #[test]
    #[ignore = "需要联网，且要设置 VIDEO_TOOLBOX_TEST_URL"]
    fn a_real_redownload_writes_the_audio_back() {
        let url = std::env::var("VIDEO_TOOLBOX_TEST_URL").expect("设置 VIDEO_TOOLBOX_TEST_URL");
        let dir = std::env::temp_dir().join("video-toolbox-e2e-redownload");
        let folder = dir.join("record");
        std::fs::create_dir_all(&folder).unwrap();
        let mut record = super::DownloadRecord::new(&url);
        record.title = "重新下载测试".to_string();
        record.folder = folder.clone();
        record.cookies = std::env::var("VIDEO_TOOLBOX_TEST_COOKIES").ok();

        let request = e2e_request(
            &dir,
            super::JobTask::RedownloadAudio {
                record: record.clone(),
            },
        );

        let outcome = run_job(request);
        assert!(outcome.error.is_none(), "错误：{:?}", outcome.error);
        let updated = outcome.record.expect("更新后的记录");
        assert_eq!(updated.id, record.id, "记录 id 不能变");
        let audio = updated.audio.expect("音频路径");
        assert!(audio.is_file(), "音频不存在：{}", audio.display());
        assert!(
            audio.starts_with(&folder),
            "音频应写回记录的目录：{}",
            audio.display()
        );
    }

    /// 真联网检查「重新下载视频」：只补视频，写回记录原来的目录，id 不变。
    ///
    /// 跑法同上，把过滤词换成 `a_real_redownload`。
    #[test]
    #[ignore = "需要联网，且要设置 VIDEO_TOOLBOX_TEST_URL"]
    fn a_real_redownload_writes_the_video_back() {
        let url = std::env::var("VIDEO_TOOLBOX_TEST_URL").expect("设置 VIDEO_TOOLBOX_TEST_URL");
        let dir = std::env::temp_dir().join("video-toolbox-e2e-redownload-video");
        let folder = dir.join("record");
        std::fs::create_dir_all(&folder).unwrap();
        let mut record = super::DownloadRecord::new(&url);
        record.title = "重新下载视频测试".to_string();
        record.folder = folder.clone();
        record.cookies = std::env::var("VIDEO_TOOLBOX_TEST_COOKIES").ok();

        let request = e2e_request(
            &dir,
            super::JobTask::RedownloadVideo {
                record: record.clone(),
            },
        );

        let outcome = run_job(request);
        assert!(outcome.error.is_none(), "错误：{:?}", outcome.error);
        let updated = outcome.record.expect("更新后的记录");
        assert_eq!(updated.id, record.id, "记录 id 不能变");
        let video = updated.video.expect("视频路径");
        assert!(video.is_file(), "视频不存在：{}", video.display());
        assert!(
            video.starts_with(&folder),
            "视频应写回记录的目录：{}",
            video.display()
        );
    }
}
