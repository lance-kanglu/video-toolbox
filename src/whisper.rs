//! 语音转文字：管理 `Whisper-Server.exe` 子进程，并通过它的 HTTP 接口上传音频。
//!
//! Whisper-Server 没有一次性转写的命令行：它的 CLI 只负责启动一个常驻 HTTP 服务，转写
//! 必须 `POST /transcribe` 上传音频、取回 JSON 里的 `text`。所以这里的做法是
//!
//! 1. 同一个进程内复用一份服务：参数 (exe / 模型 / 设备 / 端口) 不变就不再重启；
//! 2. 端口上已经有别的应用启动的 Whisper 服务时直接复用，不去抢端口；
//! 3. 服务就绪与否只看 `GET /health`，不解析日志；
//! 4. 本进程启动的服务在本进程退出时 kill 掉，别留一个占几 GB 内存的孤儿进程。
//!
//! 首次使用某个模型时服务端会去 Hugging Face 下载权重 (small 约 464 MB)，启动等待
//! 因此给到 300 秒。

use crate::config::WhisperConfig;
use crate::session::LockExt as _;
use crate::transcript::Segment;
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ureq::unversioned::multipart::Form;

/// 服务首次加载模型可能很久；超过这个时间就判定启动失败。
const START_TIMEOUT: Duration = Duration::from_secs(300);
/// 单次转写的默认预算；调用方会按视频时长放宽 (见 `download::transcription_budget`)。
pub(crate) const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(900);
/// 服务启动失败时留在内存里的 stderr 行数。
const STDERR_TAIL: usize = 8;
/// 单次读取响应体的上限：转写结果是 JSON，8 MiB 已经远超正常体量。
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// 健康检查只用一点点时间：服务没起来时不该把界面卡在探测上。
const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);

/// 一份运行期持有的 Whisper 服务。
///
/// 只保留「本进程启动的」子进程句柄；复用别人启动的服务时 `child` 为 `None`，
/// 退出时不会误杀。
pub struct WhisperService {
    server: Mutex<Option<ServerHandle>>,
}

/// 一次转写的结果：纯文本给 `transcript.txt`，带时点的分段给视觉校验。
#[derive(Clone, Debug, Default)]
pub struct Transcription {
    pub text: String,
    pub segments: Vec<Segment>,
}

impl Default for WhisperService {
    fn default() -> Self {
        Self::new()
    }
}

impl WhisperService {
    pub fn new() -> Self {
        Self {
            server: Mutex::new(None),
        }
    }

    /// 把一条本地音频转成纯文本与带时点的分段。`note` 用来把「正在启动服务」这类进度写进界面。
    pub fn transcribe(
        &self,
        exe: &Path,
        config: &WhisperConfig,
        audio: &Path,
        note: &dyn Fn(&str),
        cancelled: &dyn Fn() -> bool,
        budget: Duration,
    ) -> Result<Transcription, String> {
        self.ensure_server(exe, config, note, cancelled)?;
        if cancelled() {
            return Err("已终止当前任务".to_string());
        }

        note("正在转写音频…");
        let form = Form::new()
            .text("task", "transcribe")
            .file("file", audio)
            .map_err(|error| format!("无法读取音频文件 {}：{error}", audio.display()))?;
        let form = if config.language.trim().is_empty() || config.language.trim() == "auto" {
            form
        } else {
            form.text("language", config.language.trim())
        };

        let url = format!("http://127.0.0.1:{}/transcribe", config.port);
        let mut response = ureq::post(&url)
            .config()
            .http_status_as_error(false)
            .timeout_global(Some(budget))
            .build()
            .send(form)
            .map_err(|error| format!("请求转写接口失败：{error}"))?;

        let status = response.status().as_u16();
        let text =
            crate::net::read_limited_body(response.body_mut().as_reader(), MAX_RESPONSE_BYTES)
                .map_err(|error| format!("读取转写结果失败：{error}"))?;
        if !(200..300).contains(&status) {
            let message = describe_failure(status, &text);
            crate::logger::error(format!("Whisper 转写失败 (HTTP {status})：{message}"));
            return Err(message);
        }

        let value: Value = serde_json::from_str(&text)
            .map_err(|error| format!("转写结果不是合法 JSON：{error}"))?;
        let segments: Vec<Segment> = value
            .get("segments")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let text = item.get("text").and_then(Value::as_str)?.trim().to_string();
                        if text.is_empty() {
                            return None;
                        }
                        let start = item.get("start").and_then(Value::as_f64)?;
                        let end = item.get("end").and_then(Value::as_f64).unwrap_or(start);
                        Some(Segment { start, end, text })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let text_field = value.get("text").and_then(Value::as_str);
        if text_field.is_none() && segments.is_empty() {
            return Err("转写结果里没有 text 字段".to_string());
        }
        let from_text = text_field.map(str::trim).unwrap_or("").to_string();
        let transcript = if from_text.is_empty() {
            segments
                .iter()
                .map(|segment| segment.text.trim())
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            from_text
        };
        let transcript = transcript.trim().to_string();
        if transcript.is_empty() {
            return Err("转写结果是空的 (音频里可能没有人声)".to_string());
        }
        Ok(Transcription {
            text: transcript,
            segments,
        })
    }

    /// 立即放弃当前服务：本进程启动的服务器会被杀掉，正在等待的 HTTP 请求
    /// 随连接断开而尽快失败；外部启动的服务只清掉复用句柄，不碰别人的进程。
    ///
    /// `try_lock` 保证界面线程不会被启动循环里的 2 秒健康检查卡住。
    pub fn abort(&self) {
        let handle = match self.server.try_lock() {
            Ok(mut guard) => guard.take(),
            Err(_) => {
                crate::logger::warn("Whisper 服务正忙，取消信号会在下一个检查点生效");
                return;
            }
        };
        if handle.is_some() {
            crate::logger::warn("取消转写：关闭本进程启动的 Whisper 服务");
        }
    }

    /// 参数与端口都对得上就直接用，否则重启一份。
    fn ensure_server(
        &self,
        exe: &Path,
        config: &WhisperConfig,
        note: &dyn Fn(&str),
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        let key = ServerKey {
            exe: exe.to_path_buf(),
            model: config.model.clone(),
            device: config.device.clone(),
            port: config.port,
        };
        let mut guard = self.server.lock_recovered();

        if cancelled() {
            return Err("已终止当前任务".to_string());
        }

        let reusable = guard
            .as_mut()
            .is_some_and(|handle| handle.key == key && handle.is_alive() && health(config.port));
        if reusable {
            return Ok(());
        }
        // 参数变了、进程死了或服务没响应：全部推倒重来。
        *guard = None;

        if !exe.is_file() {
            return Err(format!(
                "未找到 Whisper-Server：{}。请在「设置 → 外部工具」里指定",
                exe.display()
            ));
        }

        // 端口上已经有一份别人启动的服务 (例如用户自己开的)，直接复用。
        if health(config.port) {
            if cancelled() {
                return Err("已终止当前任务".to_string());
            }
            crate::logger::info(format!("复用端口 {} 上已有的 Whisper 服务", config.port));
            *guard = Some(ServerHandle { key, child: None });
            return Ok(());
        }

        note("正在启动 Whisper 服务…");
        let port = config.port.to_string();
        let mut command = Command::new(exe);
        command
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &port,
                "--model",
                config.model.trim(),
                "--device",
                config.device.trim(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            // 接住 stderr：服务起不来时只报退出码看不出「模型不存在 / 端口被占」。
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        crate::logger::info(format!(
            "启动 Whisper-Server：模型 {} · 设备 {} · 端口 {} · {}",
            config.model,
            config.device,
            config.port,
            exe.display()
        ));
        let mut child = command
            .spawn()
            .map_err(|error| format!("无法启动 Whisper-Server：{error}"))?;

        // 独立线程把 stderr 读进一个有界的尾巴，失败原因随错误一起交回。
        let stderr_tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail = stderr_tail.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    let mut tail = tail.lock_recovered();
                    if tail.len() >= STDERR_TAIL {
                        tail.pop_front();
                    }
                    tail.push_back(line);
                }
            });
        }
        let stderr_hint = || {
            let lines: Vec<String> = stderr_tail.lock_recovered().iter().cloned().collect();
            if lines.is_empty() {
                String::new()
            } else {
                format!("；{}", lines.join("；"))
            }
        };

        // 等服务就绪；期间子进程先退出 (模型缺失、端口被占) 就立刻报错。
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            if cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                *guard = None;
                crate::logger::info("Whisper 服务启动被取消");
                return Err("已终止当前任务".to_string());
            }
            if let Some(status) = child
                .try_wait()
                .map_err(|error| format!("无法检查 Whisper 服务状态：{error}"))?
            {
                let code = status.code().unwrap_or(-1);
                let hint = stderr_hint();
                crate::logger::error(format!(
                    "Whisper 服务启动失败，退出码 {code} (端口 {} · 模型 {}){hint}",
                    config.port, config.model
                ));
                return Err(format!(
                    "Whisper 服务启动失败 (退出码 {code}){hint}，请检查端口 {} 是否被占用、模型 {} 是否存在",
                    config.port, config.model
                ));
            }
            if health(config.port) {
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let hint = stderr_hint();
                crate::logger::error(format!(
                    "Whisper 服务启动超时 ({} 秒 · 模型 {}){hint}",
                    START_TIMEOUT.as_secs(),
                    config.model
                ));
                return Err(format!(
                    "Whisper 服务启动超时 ({} 秒){hint}，首次使用模型 {} 需要先下载权重",
                    START_TIMEOUT.as_secs(),
                    config.model
                ));
            }
            std::thread::sleep(Duration::from_millis(400));
        }

        crate::logger::info(format!("Whisper 服务就绪 (端口 {})", config.port));
        *guard = Some(ServerHandle {
            key,
            child: Some(child),
        });
        Ok(())
    }
}

impl Drop for WhisperService {
    fn drop(&mut self) {
        *self.server.lock_recovered() = None;
    }
}

struct ServerKey {
    exe: PathBuf,
    model: String,
    device: String,
    port: u16,
}

impl PartialEq for ServerKey {
    fn eq(&self, other: &Self) -> bool {
        self.port == other.port
            && self.exe == other.exe
            && self.model == other.model
            && self.device == other.device
    }
}

/// 一份由本进程启动的服务进程；`None` 表示复用端口上已有的服务。
struct ServerHandle {
    key: ServerKey,
    child: Option<Child>,
}

impl ServerHandle {
    fn is_alive(&mut self) -> bool {
        match self.child.as_mut() {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => true,
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        if let Some(child) = self.child.as_mut() {
            crate::logger::info("关闭本进程启动的 Whisper 服务");
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// `GET /health` 返回 200 就当作就绪。
fn health(port: u16) -> bool {
    let url = format!("http://127.0.0.1:{port}/health");
    let result = ureq::get(&url)
        .config()
        .http_status_as_error(false)
        .timeout_global(Some(HEALTH_TIMEOUT))
        .build()
        .call();
    matches!(result, Ok(response) if response.status().as_u16() == 200)
}

/// 从 FastAPI 的错误体里取 `detail`，拼一句中文。
fn describe_failure(status: u16, body: &str) -> String {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| value.get("detail").cloned())
        .map(|detail| match detail {
            Value::String(text) => text,
            other => other.to_string(),
        })
        .unwrap_or_else(|| body.trim().to_string());
    let detail = if detail.is_empty() {
        "没有返回内容".to_string()
    } else {
        detail
    };
    format!("转写接口返回 {status}：{detail}")
}

#[cfg(test)]
mod tests {
    use super::describe_failure;

    #[test]
    fn fastapi_detail_is_surfaced() {
        let message = describe_failure(400, r#"{"detail":"Transcription failed: bad data"}"#);
        assert!(message.contains("400"));
        assert!(message.contains("bad data"));
    }

    #[test]
    fn an_empty_body_still_reads_well() {
        let message = describe_failure(500, "");
        assert!(message.contains("500"));
        assert!(message.contains("没有返回内容"));
    }
    #[test]
    fn aborting_without_a_server_is_idempotent() {
        let service = super::WhisperService::new();
        service.abort();
        service.abort();
    }

    #[test]
    fn the_documented_whisper_timeouts_match_the_code() {
        assert_eq!(super::START_TIMEOUT.as_secs(), 300);
        assert_eq!(super::TRANSCRIBE_TIMEOUT.as_secs(), 900);
    }
}
