//! 运行日志：追加写到配置目录下的 `logs\video-toolbox.log`。
//!
//! 只记排障要用的东西 —— 启动环境、每个工具解析到的路径、任务的阶段与失败原因 ——
//! 不记逐帧进度。文件超过 2 MB 就轮转成 `video-toolbox.1.log`，只留一份旧档。
//!
//! 落盘是进程级的全局单例：`init` 由 `main` 在读完配置后调用一次；单元测试不初始化，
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
/// 日志目录单独存一份：panic hook 在锁被占用时要绕过 SINK 直接追加。
static LOG_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 日志文件位置；界面「打开日志」与测试共用。
pub fn log_file(config_dir: &Path) -> PathBuf {
    config_dir.join("logs").join(FILE_NAME)
}

/// 打开 (必要时创建) 日志文件；目录不存在就补建。重复调用只生效第一次。
///
/// 配置目录不可写时退到 `%TEMP%\video-toolbox-logs`，至少让 panic 现场留得下来。
pub fn init(config_dir: &Path) {
    if SINK.get().is_some() {
        return;
    }
    let dir = config_dir.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(file) = open(&dir) {
        let _ = LOG_DIR.set(dir.clone());
        let _ = SINK.set(Mutex::new(Sink { dir, file }));
        return;
    }

    // 配置目录不可写：退到 %TEMP%，至少让 panic 与错误留在能找到的地方。
    let fallback = std::env::temp_dir().join("video-toolbox-logs");
    let _ = std::fs::create_dir_all(&fallback);
    if let Ok(file) = open(&fallback) {
        let _ = LOG_DIR.set(fallback.clone());
        if SINK
            .set(Mutex::new(Sink {
                dir: fallback.clone(),
                file,
            }))
            .is_ok()
        {
            warn(format!(
                "日志目录 {} 不可用，已改用 {}",
                dir.display(),
                fallback.display()
            ));
        }
    }
}

/// 当前真正在写的日志文件；日志初始化失败时为 `None`。
pub fn active_log_file() -> Option<PathBuf> {
    LOG_DIR.get().map(|dir| dir.join(FILE_NAME))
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
        write_panic(format!(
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

/// panic hook 专用写入口：不重入写路径的锁。
///
/// 正常写路径会拿 `SINK` 的锁；panic 若恰好发生在持锁期间，hook 再调 `write`
/// 会在同一线程上自锁死。这里先 `try_lock`，拿不到就直接追加到日志文件。
fn write_panic(message: String) {
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let message = crate::net::redact_text(&message);

    if let Some(sink) = SINK.get()
        && let Ok(mut sink) = sink.try_lock()
    {
        rotate_if_needed(&mut sink);
        let _ = writeln!(sink.file, "{stamp} ERROR {message}");
        let _ = sink.file.flush();
        return;
    }

    // 锁被占用 (panic 就发生在写日志里)：直接追加，panic 现场比锁的一致性重要。
    let Some(dir) = LOG_DIR.get() else {
        return;
    };
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(FILE_NAME))
    {
        let _ = writeln!(file, "{stamp} ERROR {message}");
        let _ = file.flush();
    }
}

/// 已经持有写锁时直接补一行：这里不能再走 `write()`，否则同一线程重入锁。
fn write_locked(sink: &mut Sink, message: &str) {
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let message = crate::net::redact_text(message);
    let _ = writeln!(sink.file, "{stamp} ERROR {message}");
    let _ = sink.file.flush();
}

/// 清掉除最新一份以外的时间戳回退档案；`video-toolbox.log` 与 `.1.log` 不动。
fn prune_fallback_logs(dir: &Path, keep: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("video-toolbox.") || !name.ends_with(".log") {
            continue;
        }
        if name == FILE_NAME || name == ROTATED_NAME {
            continue;
        }
        let path = entry.path();
        if path == keep {
            continue;
        }
        let _ = std::fs::remove_file(&path);
    }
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
            // 回退文件也只留一份，不能每轮转一次就多一个时间戳档案。
            prune_fallback_logs(&sink.dir, &fallback);
            // 这里已经持有写锁，不能再调 `error()` (会重入同一把锁)。
            write_locked(
                sink,
                &format!(
                    "日志轮转失败：{} 无法改名为 {}，已改用 {}",
                    path.display(),
                    ROTATED_NAME,
                    fallback.display()
                ),
            );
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

    /// `.1` 被占用时走时间戳回退：这条路径以前会在持锁状态下再调 `error()` 自锁死，
    /// 而且每轮转一次就多攒一个回退档案。
    #[test]
    fn a_locked_rotated_name_uses_a_timestamped_fallback_without_deadlock() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-log-fallback-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("video-toolbox.log");
        std::fs::write(
            &path, b"old
",
        )
        .unwrap();
        for name in [
            "video-toolbox.20250101-000000.000.log",
            "video-toolbox.20250102-000000.000.log",
        ] {
            std::fs::write(dir.join(name), b"old fallback").unwrap();
        }
        let rotated = dir.join("video-toolbox.1.log");
        std::fs::write(&rotated, b"rotated old").unwrap();
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1)
            .open(&rotated)
            .unwrap();

        let mut sink = Sink {
            dir: dir.clone(),
            file: open(&dir).unwrap(),
        };
        rotate(&mut sink);
        drop(lock);

        // 轮转失败要写进新文件，并且之后还能继续写。
        sink.file
            .write_all(
                b"next line
",
            )
            .unwrap();
        sink.file.flush().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("日志轮转失败"), "轮转失败要留记录：{text}");
        assert!(text.contains("next line"), "轮转后应能继续写：{text}");

        // 回退档案只保留最新一份；`.1` 与被占用的旧档都没被动。
        let fallbacks: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| {
                name.starts_with("video-toolbox.")
                    && name.ends_with(".log")
                    && name != "video-toolbox.log"
                    && name != "video-toolbox.1.log"
            })
            .collect();
        assert_eq!(fallbacks.len(), 1, "回退档案只留一份：{fallbacks:?}");
        assert_eq!(std::fs::read_to_string(&rotated).unwrap(), "rotated old");

        let _ = std::fs::remove_dir_all(&dir);
    }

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
