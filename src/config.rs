//! 用户配置：外部工具的路径覆盖。
//!
//! 默认落在 `%APPDATA%\video-toolbox\config.json`；启动参数 `--config-dir <目录>` 可以
//! 把这一次运行的配置换到别处，调试与截图核对时用它避开真实配置。
//!
//! 文件里只存「用户手动指定过」的路径：字段为 null 表示跟随自动检测 (环境变量 → PATH)。
//! 这样升级或换机之后不会拿着一条已经失效的旧路径。

use std::path::PathBuf;

/// 改配置目录的启动参数。
pub const CONFIG_DIR_ARG: &str = "--config-dir";
const FILE_NAME: &str = "config.json";

pub struct Config {
    pub dir: PathBuf,
    pub ffprobe: Option<String>,
    pub mediainfo: Option<String>,
}

impl Config {
    /// 读取配置；目录或文件缺失、内容损坏都退回「全部自动检测」。
    pub fn load() -> Self {
        let dir = config_dir_from_args(std::env::args().skip(1)).unwrap_or_else(default_dir);
        let mut config = Self {
            dir,
            ffprobe: None,
            mediainfo: None,
        };
        if let Ok(text) = std::fs::read_to_string(config.path()) {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                config.ffprobe = string_field(&value, "ffprobe");
                config.mediainfo = string_field(&value, "mediainfo");
            }
        }
        config
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(FILE_NAME)
    }

    /// 写回磁盘。失败保持静默：配置只是便利项，不该挡住界面。
    pub fn save(&self) {
        let value = serde_json::json!({
            "ffprobe": self.ffprobe.as_deref(),
            "mediainfo": self.mediainfo.as_deref(),
        });
        let Ok(text) = serde_json::to_string_pretty(&value) else {
            return;
        };
        if std::fs::create_dir_all(&self.dir).is_ok() {
            let _ = std::fs::write(self.path(), text);
        }
    }
}

fn string_field(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(|field| field.as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// 解析 `--config-dir <目录>` 与 `--config-dir=<目录>` 两种写法。
pub fn config_dir_from_args(mut args: impl Iterator<Item = String>) -> Option<PathBuf> {
    let inline_prefix = format!("{CONFIG_DIR_ARG}=");
    while let Some(arg) = args.next() {
        if arg == CONFIG_DIR_ARG {
            if let Some(value) = args.next() {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(PathBuf::from(value));
                }
            }
        } else if let Some(value) = arg.strip_prefix(&inline_prefix) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(PathBuf::from(value));
            }
        }
    }
    None
}

/// `%APPDATA%\video-toolbox`；没有 APPDATA 时退到当前目录下的隐藏文件夹。
fn default_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(|base| PathBuf::from(base).join("video-toolbox"))
        .unwrap_or_else(|| PathBuf::from(".video-toolbox"))
}

#[cfg(test)]
mod tests {
    use super::config_dir_from_args;
    use std::path::PathBuf;

    fn parse(args: &[&str]) -> Option<PathBuf> {
        config_dir_from_args(args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn reads_the_config_dir_argument_in_both_spellings() {
        assert_eq!(
            parse(&["--config-dir", "D:\\tmp"]),
            Some(PathBuf::from("D:\\tmp"))
        );
        assert_eq!(
            parse(&["--config-dir=D:\\tmp"]),
            Some(PathBuf::from("D:\\tmp"))
        );
        assert_eq!(
            parse(&["--other", "--config-dir", "D:\\tmp", "--last"]),
            Some(PathBuf::from("D:\\tmp"))
        );
    }

    #[test]
    fn ignores_a_missing_or_empty_config_dir() {
        assert_eq!(parse(&["--config-dir"]), None);
        assert_eq!(parse(&["--config-dir", "  "]), None);
        assert_eq!(parse(&["--config-dir="]), None);
        assert_eq!(parse(&[]), None);
    }
}
