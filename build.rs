//! 构建脚本：把 `icon.ico` 写进 exe 的资源段。
//!
//! GPUI 的 Windows 后端注册窗口类时按资源 ID 1 取图标 (`LoadImageW` + `ID 1`)，
//! 而 `winresource` 的 `set_icon` 正好用 ID 1，所以 exe 图标、窗口标题栏与任务栏
//! 图标一起生效，运行时不必再调 `WM_SETICON`。
//!
//! 非 Windows 目标什么都不做；本项目的窗口子系统本来就只在 Windows 上成立。

fn main() {
    println!("cargo:rerun-if-changed=icon.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut resource = winresource::WindowsResource::new();
    resource
        .set_icon("icon.ico")
        // 资源管理器「属性 → 详细信息」里那几行：默认取 Cargo.toml，这里换成中文的。
        .set(
            "FileDescription",
            "视频工具箱：拖入视频即可分析、转换，填链接即可下载、转写与总结",
        )
        .set("ProductName", "视频工具箱")
        .set("OriginalFilename", "video-toolbox.exe");
    resource.compile().unwrap_or_else(|error| {
        panic!("嵌入程序图标失败：{error}\n需要 Windows SDK 的 rc.exe (MSVC 工具链) 或 MinGW 的 windres.exe")
    });
}
