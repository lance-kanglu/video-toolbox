//! 运行日志：追加写到配置目录下的 `logs\video-toolbox.log`。
//!
//! 只记排障要用的东西 —— 启动环境、每个工具解析到的路径、任务的阶段与失败原因 ——
//! 不记逐帧进度。文件超过 2 MB 就轮转成 `video-toolbox.1.log`，只留一份旧档。
//!
//! 托盘是进程级的全局单例：`init` 由 `main` 在读完配置后调用一次；单元测试不初始化，
//! 所有写日志的调用自动变成空操作。

use crate::session::LockExt as _;
use std::any::Any;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const FILE_NAME: &str = "video-toolbox.log";
const ROTATED_NAME: &str = "video-toolbox.1.log";
const MAX_BYTES: u64 = 2 * 1024 * 1024;

struct Sink {
    dir: PathBuf,
    file: File,
}

static SINK: OnceLock<Mutex<Sink>> = OnceLock::new();

/// 打开 (必要时创建) 日志文件；目录不存在就补建。重复调用只生效第一次。
/// 日志文件位置；界面「打开日志」与测试共用。
pub fn log_file(config_dir: &Path) -> PathBuf {
    config_dir.join("logs").join(FILE_NAME)
}

pub fn init(config_dir: &Path) {
    if SINK.get().is_some() {
        return;
    }
    let dir = config_dir.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let Ok(file) = open(&dir) else {
        return;
    };
    let _ = SINK.set(Mutex::new(Sink { dir, file }));
}

pub fn info(message: impl AsRef<str>) {
    write("INFO ", message.as_ref());
}

pub fn warn(message: impl AsRef<str>) {
    write("WARN ", message.as_ref());
}

pub fn error(message: impl AsRef<str>) {
    write("ERROR", message.as_ref());
}

/// 把 panic payload 里的文字取出来；`&str`、`String` 之外的类型给一句占位。
pub fn panic_payload(payload: &(dyn Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "未知类型的 panic 内容".to_string()
    }
}

/// 启动时装一次 panic hook：窗口子系统没有控制台，默认输出没人看得见。
///
/// 记下 message、源文件与行列号，再强制抓一份 backtrace；`catch_unwind` 只吞掉
/// unwind，hook 仍然会先跑，所以工作线程里的 panic 也能在日志里留下完整现场。
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let message = panic_payload(info.payload());
        let location = info
            .location()
            .map(|location| {
                format!(
                    "{}:{}:{}",
                    location.file(),
                    location.line(),
                    location.column()
                )
            })
            .unwrap_or_else(|| "未知位置".to_string());
        let thread = std::thread::current()
            .name()
            .unwrap_or("未命名线程")
            .to_string();
        let backtrace = std::backtrace::Backtrace::force_capture();
        error(format!(
            "线程 panic：{thread} · {message} · 位置 {location}\n{backtrace}"
        ));
    }));
}

fn open(dir: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(FILE_NAME))
}

fn write(level: &str, message: &str) {
    let Some(sink) = SINK.get() else {
        return;
    };
    let mut sink = sink.lock_recovered();
    rotate_if_needed(&mut sink);
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    // 兜底脱敏：调用方大多已经处理过，但日志是最后一道防线，URL 查询串与
    // `Bearer` / `sk-` 一类密钥不能因为新调用点漏了而落盘。
    let message = crate::net::redact_text(message);
    let line = format!("{stamp} {level} {message}\n");
    let _ = sink.file.write_all(line.as_bytes());
    let _ = sink.file.flush();
}

/// 超过上限就把当前文件改名成 `.1`；换名失败时退到时间戳名或截断，并留下记录。
fn rotate_if_needed(sink: &mut Sink) {
    let path = sink.dir.join(FILE_NAME);
    let too_big = std::fs::metadata(&path)
        .map(|meta| meta.len() > MAX_BYTES)
        .unwrap_or(false);
    if !too_big {
        return;
    }
    rotate(sink);
}

/// 执行一次轮转。失败不能让日志无限增长，也不能静默失败。
fn rotate(sink: &mut Sink) {
    let path = sink.dir.join(FILE_NAME);
    if std::fs::rename(&path, sink.dir.join(ROTATED_NAME)).is_ok() {
        if let Ok(file) = open(&sink.dir) {
            sink.file = file;
        }
        return;
    }

    // `.1` 可能正被别的进程占用：换一个带时间戳的名字再试。
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S%.3f");
    let fallback = sink.dir.join(format!("video-toolbox.{stamp}.log"));
    match std::fs::rename(&path, &fallback) {
        Ok(()) => {
            if let Ok(file) = open(&sink.dir) {
                sink.file = file;
            }
            error(format!(
                "日志轮转失败：{} 无法改名为 {}，已改用 {}",
                path.display(),
                ROTATED_NAME,
                fallback.display()
            ));
        }
        Err(rename_error) => {
            // 两个名字都换不了：截断当前文件，至少保证体积不继续膨胀。
            match OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&path)
            {
                Ok(mut file) => {
                    let _ = writeln!(
                        file,
                        "{stamp} ERROR 日志轮转失败：{rename_error}；已截断当前文件"
                    );
                    sink.file = file;
                }
                Err(truncate_error) => {
                    // 连截断都做不到：把错误写进当前句柄，继续用旧文件。
                    let _ = writeln!(
                        sink.file,
                        "{stamp} ERROR 日志轮转失败：{rename_error}；截断也失败：{truncate_error}；继续写当前文件"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::panic_payload;
    use std::any::Any;

    #[test]
    fn panic_payload_reads_str_and_string() {
        let literal: Box<dyn Any + Send> = Box::new("静态原因");
        assert_eq!(panic_payload(&*literal), "静态原因");

        let owned: Box<dyn Any + Send> = Box::new(String::from("线程 panic"));
        assert_eq!(panic_payload(&*owned), "线程 panic");

        // 非字符串 payload 不能把进程再吓一跳，给一句可检索的占位。
        let other: Box<dyn Any + Send> = Box::new(42u32);
        assert!(panic_payload(&*other).contains("未知类型"));
    }
}

#[cfg(all(test, windows))]
mod rotate_tests {
    use super::{Sink, open, rotate};
    use std::io::Write as _;
    use std::os::windows::fs::OpenOptionsExt as _;

    #[test]
    fn a_locked_log_falls_back_and_records_the_failure() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-log-rotate-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("video-toolbox.log");
        std::fs::write(&path, b"old\n").unwrap();

        // 不含 FILE_SHARE_DELETE 的句柄会让 rename 失败，正好模拟「日志被占用」。
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1 | 0x2)
            .open(&path)
            .unwrap();
        let mut sink = Sink {
            dir: dir.clone(),
            file: open(&dir).unwrap(),
        };
        rotate(&mut sink);
        drop(lock);

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("日志轮转失败"),
            "轮转失败必须留下记录：{text}"
        );

        // 轮转失败后仍要能继续写，不能把日志通道弄丢。
        sink.file.write_all(b"next line\n").unwrap();
        sink.file.flush().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("next line"), "轮转后应能继续写：{text}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
