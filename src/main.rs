//! 视频工具箱：启动入口、窗口参数与启动主题。
//!
//! 顺序有讲究：启动主题要在开窗之前算好 (首帧才是对的)，材质要在界面构造之前挂上
//! (界面构造时的主题同步要读材质是否真的生效)。
//!
//! 窗口子系统无条件取 Windows：调试构建也不带控制台，双击与 `cargo run` 都是一样的
//! 观感。代价是 `println!` 不再有输出；调用外部命令由调用方带 `CREATE_NO_WINDOW`，
//! 与这里配套 (见 `probe::run`)。

#![cfg_attr(windows, windows_subsystem = "windows")]

mod ai;
mod app;
mod config;
mod convert;
mod download;
mod icon_toggle;
mod logger;
mod net;
mod pages;
mod platform;
mod probe;
mod providers;
mod session;
mod theme;
mod tools;
mod transcript;
mod visual;
mod whisper;

use gpui_kit::*;

fn main() {
    let config = config::Config::load();
    // 日志跟着配置目录走，启动的第一条要能在后面的排障里对得上。
    logger::init(&config.dir);
    // 窗口子系统没有控制台：panic 必须进日志，否则只剩一句「线程异常退出」。
    logger::install_panic_hook();
    // 配置在 logger 初始化前就读完了，版本提示在这里补写。
    for warning in &config.load_warnings {
        logger::warn(warning);
    }
    // 同一配置目录只允许一个实例：第二次双击激活已有窗口，避免两个进程抢
    // downloads.json、Whisper 端口与同名下载目录。`--config-dir` 不同则互不影响。
    if !platform::claim_single_instance(&config.dir) {
        return;
    }
    logger::info(format!(
        "启动 v{} · 配置目录 {}",
        env!("CARGO_PKG_VERSION"),
        config.dir.display()
    ));
    // 子进程 (ffmpeg / Whisper-Server / yt-dlp) 的生命周期挂到本进程上：
    // 关窗、崩溃或被任务管理器结束时都不留孤儿。
    platform::init_child_reaper();
    logger::info(format!(
        "子进程回收：{}",
        if platform::child_reaper_active() {
            "Job Object"
        } else {
            "未启用 (关窗取消 + 超时)"
        }
    ));
    // 系统够格才按非不透明创建；挂不上会由 apply_mica 还原成不透明。
    let background = if platform::mica_supported() {
        WindowBackgroundAppearance::MicaBackdrop
    } else {
        WindowBackgroundAppearance::Opaque
    };

    gpui_kit::application()
        // 漏掉 assets 时所有图标静默不渲染，且不报错。
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            // 组件内建文案 (日期选择、剪贴板提示等) 中文化。
            gpui_kit::component::set_locale("zh-CN");

            let startup = theme::StartupTheme::resolve(cx);
            logger::info(format!(
                "主题 {:?} · 系统主题色 {}",
                startup.mode,
                startup
                    .primary
                    .map(|hex| format!("#{hex:06X}"))
                    .unwrap_or_else(|| "未取到".to_string())
            ));

            let opened = gpui_kit::open_window(
                WindowOptions {
                    // 客户区逻辑像素：1024 × 640，取显示器可见区域的中心。
                    window_bounds: Some(WindowBounds::centered(
                        None,
                        size(px(1024.), px(640.)),
                        cx,
                    )),
                    // 最小 600 × 400。
                    window_min_size: Some(size(px(600.), px(400.))),
                    window_background: background,
                    titlebar: Some(TitlebarOptions {
                        title: Some(platform::window_title().into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    // 挂材质要排在界面构造之前：界面里的主题同步会读 mica_active()。
                    platform::apply_mica(window);
                    // 记录本配置目录的窗口 PID，第二次启动按它精确激活这一份。
                    platform::record_instance_window(window, &config.dir);

                    // 主题 + 系统主题色 + 根表面处理；返回内容区要用的不透明调色板。
                    let palette = startup.apply(cx);
                    platform::set_titlebar_dark(window, startup.mode.is_dark());

                    cx.new(|cx| {
                        app::AppView::new(
                            startup.mode,
                            startup.primary,
                            startup.forced,
                            palette,
                            config,
                            window,
                            cx,
                        )
                    })
                },
            );
            // 窗口没开起来时状态栏都没有，只能弹系统对话框。
            cx.spawn(async move |_| {
                if let Err(error) = opened.await {
                    let message = format!("打开窗口失败：{error:?}");
                    logger::error(message.clone());
                    platform::fatal_dialog(&message);
                    std::process::exit(1);
                }
            })
            .detach();
        });
}
