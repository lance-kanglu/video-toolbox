//! 启动主题、系统主题色与界面调色板。
//!
//! 三条硬约束，顺序错了就会闪一帧默认浅色：
//! 1. `Theme::change` 会按注册的主题重解析整份颜色，主题色必须排在它之后写；
//! 2. 根表面令牌 (gpui-component 根插件铺满整窗的那层底色) 也要在之后处理，不然重启一次就被覆盖；
//! 3. 调色板要在把根表面改成透明之前取下来 —— 内容区还要用它铺不透明底。

use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::*;
use gpui_kit_skeuomorph::{brightness, foreground_on};

/// 启动时强制深浅色，供截图核对构造确定的画面 (light / dark)。
pub const THEME_ENV: &str = "VIDEO_TOOLBOX_THEME";

/// 启动主题的解析结果。
#[derive(Clone, Copy)]
pub struct StartupTheme {
    pub mode: ThemeMode,
    /// 系统主题色 (0xRRGGBB)；取不到时保留组件默认 primary。
    pub primary: Option<u32>,
    /// 由环境变量指定：等同用户已手动选过，运行中不再跟随系统。
    pub forced: bool,
}

impl StartupTheme {
    /// 读取系统深浅色与系统主题色。要在 `gpui_kit::init` 之后、开窗之前调用。
    pub fn resolve(cx: &App) -> Self {
        let forced = match std::env::var(THEME_ENV).ok().as_deref() {
            Some("dark") => Some(ThemeMode::Dark),
            Some("light") => Some(ThemeMode::Light),
            _ => None,
        };
        Self {
            mode: forced.unwrap_or_else(|| ThemeMode::from(cx.window_appearance())),
            primary: crate::platform::system_accent(),
            forced: forced.is_some(),
        }
    }

    /// 应用启动主题，返回内容区要用的不透明调色板。
    pub fn apply(&self, cx: &mut App) -> Palette {
        apply_mode(self.mode, self.primary, cx)
    }
}

/// 界面各处的固定口径色值。`cx.theme()` 的借用会传染整段 render，所以一次取好、按值传。
#[derive(Clone, Copy)]
pub struct Palette {
    /// 内容区底色。根表面挂着材质时它仍然是完全不透明的。
    pub panel: Hsla,
    pub border: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    /// 弱底色 (顶栏之外的浅色分区、拖放区)。
    pub muted_bg: Hsla,
    pub primary: Hsla,
    pub ring: Hsla,
    pub radius: Pixels,
    pub radius_lg: Pixels,
    pub dark: bool,
}

impl Palette {
    fn capture(cx: &App) -> Self {
        let theme = cx.theme();
        Self {
            panel: theme.background,
            border: theme.border,
            text: theme.foreground,
            muted: theme.muted_foreground,
            muted_bg: theme.muted,
            primary: theme.primary,
            ring: theme.ring,
            radius: theme.radius,
            radius_lg: theme.radius_lg,
            dark: theme.mode.is_dark(),
        }
    }
}

/// 切换深浅色并重放主题色与根表面处理，返回新的调色板。
///
/// 每次换模式都要重放后两步：`Theme::change` 会把它们重置回注册时的值。
pub fn apply_mode(mode: ThemeMode, primary: Option<u32>, cx: &mut App) -> Palette {
    Theme::change(mode, None, cx);
    if let Some(hex) = primary {
        write_primary(hex, cx);
    }
    // 必须在改成透明之前取：内容区要拿它铺不透明底。
    let palette = Palette::capture(cx);
    if crate::platform::mica_active() {
        Theme::update(cx, |theme| {
            let background = theme.colors.background;
            theme.colors.background = background.opacity(0.0);
        });
    }
    palette
}

/// 把系统主题色写成 primary，并顺带推导悬停 / 按下 / 前景三档。
///
/// 前景按 primary 的 WCAG 相对亮度二选一：黄色这类浅强调色配白字看不清。
fn write_primary(hex: u32, cx: &mut App) {
    let primary: Hsla = rgb(hex).into();
    let hover = brightness(primary, 1.08);
    let active = brightness(primary, 0.86);
    let foreground = foreground_on(primary);
    Theme::update(cx, |theme| {
        theme.colors.primary = primary;
        theme.colors.primary_hover = hover;
        theme.colors.primary_active = active;
        theme.colors.primary_foreground = foreground;
    });
}

/// 深浅色对应的分段控件下标 (左边是浅色)。
pub fn mode_index(mode: ThemeMode) -> usize {
    if mode.is_dark() { 1 } else { 0 }
}
