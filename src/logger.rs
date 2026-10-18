//! 运行日志：追加写到配置目录下的 `logs\video-toolbox.log`。
//!
//! 只记排障要用的东西 —— 启动环境、每个工具解析到的路径、任务的阶段与失败原因 ——
//! 不记逐帧进度。文件超过 2 MB 就轮转成 `video-toolbox.1.log`，只留一份旧档。
//!
//! 托盘是进程级的全局单例：`init` 由 `main` 在读完配置后调用一次；单元测试不初始化，
//! 所有写日志的调用自动变成空操作。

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
    let Ok(mut sink) = sink.lock() else {
        return;
    };
    rotate_if_needed(&mut sink);
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let line = format!("{stamp} {level} {message}\n");
    let _ = sink.file.write_all(line.as_bytes());
    let _ = sink.file.flush();
}

/// 超过上限就把当前文件改名成 `.1`，再开一个空的继续写。
fn rotate_if_needed(sink: &mut Sink) {
    let path = sink.dir.join(FILE_NAME);
    let too_big = std::fs::metadata(&path)
        .map(|meta| meta.len() > MAX_BYTES)
        .unwrap_or(false);
    if !too_big {
        return;
    }
    if std::fs::rename(&path, sink.dir.join(ROTATED_NAME)).is_ok()
        && let Ok(file) = open(&sink.dir)
    {
        sink.file = file;
    }
}
