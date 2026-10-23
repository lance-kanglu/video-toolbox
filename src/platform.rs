//! 窗口层接线：窗口标题、窗口置顶、系统主题色、DWM 标题栏深浅与 Mica 系统背景材质。
//!
//! 这里只碰窗口与系统信息，不知道宿主界面长什么样，所以留在应用外壳而不进样式库。
//! 非 Windows 目标全部退化为 no-op，保证跨平台仍能编译。
//!
//! 材质的两条硬约束：
//! 1. 窗口背景取 `MicaBackdrop` 时才按半透明合成；系统不支持时保持 `Opaque`；
//! 2. 挂材质失败必须把窗口还原成不透明 ——「透明 + 没材质」透出来的是桌面本身，
//!    比不做更糟。界面只认 [`mica_active`] 这一个状态量。

use gpui_kit::*;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

/// 材质真的被 DWM 收下了 (而不是系统够不够格)。
static MICA_ACTIVE: AtomicBool = AtomicBool::new(false);

/// 承载本进程与所有子进程的 Job Object；句柄活到进程退出，
/// 最后一个句柄关闭时 Windows 会按 `KILL_ON_JOB_CLOSE` 清掉剩下的子进程。
static CHILD_JOB: OnceLock<isize> = OnceLock::new();

/// 把当前进程放进一个「关闭即杀」的 Job Object。
///
/// 下载 / 转换 / Whisper 的子进程都继承这个 Job：关窗、崩溃或被结束进程时，
/// ffmpeg 与 Whisper-Server 不会变成孤儿继续写盘。进程可能已经被外部 Job 包住
/// (CI、某些终端)，`AssignProcessToJobObject` 会失败，此时只记日志并放弃。
pub fn init_child_reaper() -> bool {
    #[cfg(windows)]
    {
        if CHILD_JOB.get().is_some() {
            return true;
        }
        let job = unsafe { ffi::CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job == 0 {
            crate::logger::warn(format!(
                "创建 Job Object 失败：{}",
                std::io::Error::last_os_error()
            ));
            return false;
        }

        let mut info = ffi::JobExtendedLimitInformation::default();
        info.basic_limit_information.limit_flags = ffi::JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = unsafe {
            ffi::SetInformationJobObject(
                job,
                ffi::JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<ffi::JobExtendedLimitInformation>() as u32,
            )
        };
        if configured == 0 {
            crate::logger::warn(format!(
                "配置 Job Object 失败：{}",
                std::io::Error::last_os_error()
            ));
            unsafe { ffi::CloseHandle(job) };
            return false;
        }

        let assigned = unsafe { ffi::AssignProcessToJobObject(job, ffi::GetCurrentProcess()) };
        if assigned == 0 {
            crate::logger::warn(format!(
                "把本进程放进 Job Object 失败 (可能已被外部 Job 包住)：{}",
                std::io::Error::last_os_error()
            ));
            unsafe { ffi::CloseHandle(job) };
            return false;
        }

        if CHILD_JOB.set(job).is_err() {
            unsafe { ffi::CloseHandle(job) };
            return false;
        }
        crate::logger::info("已启用 Job Object：子进程随本进程退出");
        true
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Job Object 是否真的挂上了；排查孤儿进程时看它。
pub fn child_reaper_active() -> bool {
    CHILD_JOB.get().is_some()
}

/// 单实例互斥体；拿到后一直持有到进程退出，第二实例只能激活已有窗口。
static INSTANCE_MUTEX: OnceLock<isize> = OnceLock::new();

/// 按配置目录生成互斥体名：同一个配置目录只允许一个实例，不同目录互不影响。
///
/// 配置目录先尽量 canonicalize，再统一小写，避免 `D:\Temp` 与 `d:\temp` 被当成
/// 两个实例而抢同一个 `downloads.json` 与 Whisper 端口。
fn instance_key(config_dir: &Path) -> u64 {
    let canonical = std::fs::canonicalize(config_dir).unwrap_or_else(|_| config_dir.to_path_buf());
    let text = canonical.to_string_lossy().to_lowercase();
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    hash
}

/// 申请单实例。已有实例时激活它的窗口并返回 `false`，调用方应当直接退出。
pub fn claim_single_instance(config_dir: &Path) -> bool {
    #[cfg(windows)]
    {
        if INSTANCE_MUTEX.get().is_some() {
            return true;
        }
        let name = format!(r"Local\video-toolbox-{:016x}", instance_key(config_dir));
        let name = wide(&name);
        let handle = unsafe { ffi::CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
        if handle == 0 {
            crate::logger::warn(format!(
                "创建单实例互斥体失败，继续启动：{}",
                std::io::Error::last_os_error()
            ));
            return true;
        }
        if std::io::Error::last_os_error().raw_os_error() == Some(183) {
            unsafe { ffi::CloseHandle(handle) };
            crate::logger::info("已有实例在运行，激活它的窗口");
            activate_existing_window(config_dir);
            return false;
        }
        let _ = INSTANCE_MUTEX.set(handle);
        true
    }
    #[cfg(not(windows))]
    {
        let _ = config_dir;
        true
    }
}

/// 第一个实例开窗后把 PID 写进配置目录，供第二实例精确找到**自己这一份**窗口。
///
/// 只按标题找会串台：不同 `--config-dir` 允许多开，但标题都一样。PID 文件与
/// 互斥体同属一个配置目录，第二实例只会激活同目录的那一份。
pub fn record_instance_window(window: &Window, config_dir: &Path) {
    #[cfg(windows)]
    {
        if hwnd_of(window).is_none() {
            crate::logger::warn("无法取得窗口句柄，跳过单实例 PID 记录");
            return;
        }
        let _ = std::fs::create_dir_all(config_dir);
        let path = config_dir.join("instance.pid");
        match std::fs::write(&path, std::process::id().to_string()) {
            Ok(()) => crate::logger::info(format!("单实例 PID 已写入 {}", path.display())),
            Err(error) => crate::logger::warn(format!("写单实例 PID 失败：{error}")),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (window, config_dir);
    }
}

/// 退出时删掉 PID 文件：留着会让下一次启动误以为窗口还在。
pub fn release_instance_window(config_dir: &Path) {
    #[cfg(windows)]
    {
        let path = config_dir.join("instance.pid");
        match std::fs::remove_file(&path) {
            Ok(()) => crate::logger::info("单实例 PID 已删除"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => crate::logger::warn(format!("删除单实例 PID 失败：{error}")),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = config_dir;
    }
}

/// 启动失败的最后出口：窗口没开起来时连状态栏都没有，只能弹系统对话框。
pub fn fatal_dialog(message: &str) {
    crate::logger::error(message);
    #[cfg(windows)]
    {
        let text = wide(message);
        let caption = wide(&window_title());
        const MB_ICONERROR: u32 = 0x0000_0010;
        unsafe {
            ffi::MessageBoxW(0, text.as_ptr(), caption.as_ptr(), MB_ICONERROR);
        }
    }
    #[cfg(not(windows))]
    {
        eprintln!("{message}");
    }
}

#[cfg(windows)]
static TARGET_PID: AtomicU32 = AtomicU32::new(0);
#[cfg(windows)]
static FOUND_HWND: AtomicIsize = AtomicIsize::new(0);

#[cfg(windows)]
extern "system" fn find_window_by_pid(hwnd: isize, _: isize) -> i32 {
    let mut pid = 0u32;
    unsafe { ffi::GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid == TARGET_PID.load(Ordering::Relaxed) && unsafe { ffi::IsWindowVisible(hwnd) } != 0 {
        FOUND_HWND.store(hwnd, Ordering::Relaxed);
        return 0;
    }
    1
}

/// 激活同配置目录的已有窗口：只按 PID 文件精确找。
///
/// 标题对不同 `--config-dir` 是相同的，PID 缺失时按标题查找会激活另一份实例；
/// 这时宁可不动作，也不能把用户带到错误的窗口。
#[cfg(windows)]
fn activate_existing_window(config_dir: &Path) {
    let pid_file = config_dir.join("instance.pid");
    let Some(pid) = std::fs::read_to_string(&pid_file)
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
    else {
        crate::logger::warn("已有实例，但没有 PID 文件；不按标题猜测，避免激活别的配置目录");
        return;
    };
    TARGET_PID.store(pid, Ordering::Relaxed);
    FOUND_HWND.store(0, Ordering::Relaxed);
    unsafe { ffi::EnumWindows(find_window_by_pid, 0) };
    let hwnd = FOUND_HWND.load(Ordering::Relaxed);
    if hwnd == 0 {
        // PID 文件在、窗口还没出来：可能正在启动或刚退出，别去猜。
        crate::logger::warn("同配置目录的实例窗口尚未就绪");
        return;
    }
    unsafe {
        if ffi::IsIconic(hwnd) != 0 {
            ffi::ShowWindow(hwnd, 9); // SW_RESTORE
        }
        ffi::BringWindowToTop(hwnd);
        ffi::SetForegroundWindow(hwnd);
    }
}

/// `DWMWA_SYSTEMBACKDROP_TYPE` 到 Windows 11 22H2 (build 22621) 才有。
const MICA_MIN_BUILD: u32 = 22621;

/// DWM 画在窗口背后的材质是否已经生效。
pub fn mica_active() -> bool {
    MICA_ACTIVE.load(Ordering::Relaxed)
}

/// 系统版本够不够格挂材质。决定窗口要不要按非不透明创建。
pub fn mica_supported() -> bool {
    #[cfg(windows)]
    {
        windows_build() >= MICA_MIN_BUILD
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// 挂 Mica，返回是否真的挂上；失败会把窗口背景还原成不透明。
///
/// 要排在界面构造之前调用：界面里的主题同步会读 [`mica_active`]。
pub fn apply_mica(window: &Window) -> bool {
    #[cfg(windows)]
    let applied = mica_supported() && {
        use std::ffi::c_void;
        const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
        const DWMSBT_MAINWINDOW: i32 = 2;
        hwnd_of(window).is_some_and(|hwnd| unsafe {
            ffi::DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &DWMSBT_MAINWINDOW as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            ) == 0
        })
    };
    #[cfg(not(windows))]
    let applied = false;

    if !applied {
        // 挂不上就别留一个透明窗口：没有材质时透出来的是桌面本身。
        window.set_background_appearance(WindowBackgroundAppearance::Opaque);
    }
    MICA_ACTIVE.store(applied, Ordering::Relaxed);
    applied
}

/// 让 DWM 非客户区 (标题栏与窗口边框) 跟随应用深浅色。
pub fn set_titlebar_dark(window: &Window, dark: bool) -> bool {
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
        const DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1: u32 = 19;
        let Some(hwnd) = hwnd_of(window) else {
            return false;
        };
        let value: i32 = if dark { 1 } else { 0 };
        let ok = |attribute: u32| unsafe {
            ffi::DwmSetWindowAttribute(
                hwnd,
                attribute,
                &value as *const i32 as *const c_void,
                std::mem::size_of::<i32>() as u32,
            ) == 0
        };
        // 属性号 20 从 Windows 10 2004 起才有，老系统只认 19。
        ok(DWMWA_USE_IMMERSIVE_DARK_MODE) || ok(DWMWA_USE_IMMERSIVE_DARK_MODE_BEFORE_20H1)
    }
    #[cfg(not(windows))]
    {
        let _ = (window, dark);
        false
    }
}

/// 置顶 / 取消置顶窗口，返回系统是否照做。
///
/// 用 `SetWindowPos` 直接换 Z 序里的位置，不动尺寸与位置，也不抢焦点 (置顶按钮点完
/// 焦点仍留在窗口里)；`HWND_TOPMOST` 之后即使点到别的窗口，本窗口也仍在最上层。
pub fn set_always_on_top(window: &Window, always_on_top: bool) -> bool {
    #[cfg(windows)]
    {
        const SWP_NOSIZE: u32 = 0x0001;
        const SWP_NOMOVE: u32 = 0x0002;
        const SWP_NOACTIVATE: u32 = 0x0010;
        /// Z 序插入点：一直保持在最上层。
        const HWND_TOPMOST: isize = -1;
        /// Z 序插入点：回到普通窗口那一层。
        const HWND_NOTOPMOST: isize = -2;

        let Some(hwnd) = hwnd_of(window) else {
            return false;
        };
        let insert_after = if always_on_top {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        unsafe {
            ffi::SetWindowPos(
                hwnd,
                insert_after,
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE,
            ) != 0
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (window, always_on_top);
        false
    }
}

/// 标题栏同步的缓存。渲染每帧都调用，但只在目标或系统外观真的变了时才碰系统接口。
#[derive(Default)]
pub struct TitlebarAppearance {
    applied: Option<(bool, WindowAppearance)>,
}

impl TitlebarAppearance {
    pub fn sync(&mut self, window: &Window, dark: bool) {
        let system = window.appearance();
        // 缓存必须连当时的系统外观一起记：系统主题一变，GPUI 会把非客户区改回系统
        // 那一套；此时应用主题和目标 dark 都没变，只比 dark 就再也不会纠正。
        if self.applied == Some((dark, system)) {
            return;
        }
        if set_titlebar_dark(window, dark) {
            self.applied = Some((dark, system));
        }
    }
}

// -------------------------------------------------------------- 窗口标题

/// 窗口标题：程序名 + 一个英文空格 + 版本号。
///
/// 版本取 `Cargo.toml` 的 `version` (编译期由 `env!` 注入 `CARGO_PKG_VERSION`)，展示时
/// 末位为 0 则省略 (1.1.0 → v1.1)，与 README 的版本写法一致。
pub fn window_title() -> String {
    format!("视频工具箱 v{}", display_version(env!("CARGO_PKG_VERSION")))
}

/// 版本号的展示写法：末位是 0 就省掉那一位 (1.1.0 → 1.1、1.0.0 → 1.0)，不是 0 则整段
/// 保留 (1.1.1 → 1.1.1)。输入按 Cargo 的三段式 `major.minor.patch` 来。
fn display_version(version: &str) -> &str {
    version.strip_suffix(".0").unwrap_or(version)
}

/// 读取系统主题色 (0xRRGGBB)。
///
/// 注册表三处按可靠性排：AccentPalette 第 4 项 (偏移 12) 与 WinRT 的 Accent 逐位相同；
/// AccentColorMenu 老系统也有；DWM 那份在关掉「标题栏显示主题色」后就不再刷新，只能垫底。
pub fn system_accent() -> Option<u32> {
    #[cfg(windows)]
    {
        const ACCENT_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent";
        const DWM_KEY: &str = "Software\\Microsoft\\Windows\\DWM";

        if let Some(bytes) = reg_binary(ACCENT_KEY, "AccentPalette") {
            // 8 个色调各 4 字节，第 4 项是基准色；形状不对就别猜。
            if bytes.len() >= 16 {
                let value = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
                return Some(abgr_to_rgb(value));
            }
        }
        if let Some(value) = reg_dword(ACCENT_KEY, "AccentColorMenu") {
            return Some(abgr_to_rgb(value));
        }
        if let Some(value) = reg_dword(DWM_KEY, "AccentColor") {
            return Some(abgr_to_rgb(value));
        }
        None
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// 32 位 ABGR (与 Win32 的 COLORREF 同序) 转 0xRRGGBB。
pub fn abgr_to_rgb(value: u32) -> u32 {
    ((value & 0x0000_00ff) << 16) | (value & 0x0000_ff00) | ((value >> 16) & 0x0000_00ff)
}

#[cfg(windows)]
fn hwnd_of(window: &Window) -> Option<isize> {
    use raw_window_handle::RawWindowHandle;
    match raw_window_handle::HasWindowHandle::window_handle(window)
        .ok()?
        .as_raw()
    {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

#[cfg(windows)]
mod ffi {
    use std::ffi::c_void;

    pub type Hkey = isize;
    /// `HKEY_CURRENT_USER` 预定义句柄：0xFFFFFFFF80000001 符号扩展到 64 位。
    pub const HKEY_CURRENT_USER: Hkey = 0xffff_ffff_8000_0001u64 as isize;

    pub const RRF_RT_REG_BINARY: u32 = 0x0000_0008;
    pub const RRF_RT_REG_DWORD: u32 = 0x0000_0010;

    /// 最后一个 Job 句柄关闭时杀掉 Job 内剩余进程。
    pub const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    pub const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> isize;
        pub fn CreateMutexW(
            attributes: *const c_void,
            initial_owner: i32,
            name: *const u16,
        ) -> isize;
        pub fn SetInformationJobObject(
            job: isize,
            info_class: u32,
            info: *const c_void,
            size: u32,
        ) -> i32;
        pub fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
        pub fn GetCurrentProcess() -> isize;
        pub fn CloseHandle(handle: isize) -> i32;
    }

    /// `JOBOBJECT_BASIC_LIMIT_INFORMATION`；字段顺序与 Win32 头文件一致。
    #[repr(C)]
    #[derive(Default)]
    pub struct JobBasicLimitInformation {
        pub per_process_user_time_limit: i64,
        pub per_job_user_time_limit: i64,
        pub limit_flags: u32,
        pub minimum_working_set_size: usize,
        pub maximum_working_set_size: usize,
        pub active_process_limit: u32,
        pub affinity: usize,
        pub priority_class: u32,
        pub scheduling_class: u32,
    }

    /// `IO_COUNTERS`。
    #[repr(C)]
    #[derive(Default)]
    pub struct IoCounters {
        pub read_operation_count: u64,
        pub write_operation_count: u64,
        pub other_operation_count: u64,
        pub read_transfer_count: u64,
        pub write_transfer_count: u64,
        pub other_transfer_count: u64,
    }

    /// `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`。
    #[repr(C)]
    #[derive(Default)]
    pub struct JobExtendedLimitInformation {
        pub basic_limit_information: JobBasicLimitInformation,
        pub io_info: IoCounters,
        pub process_memory_limit: usize,
        pub job_memory_limit: usize,
        pub peak_process_memory_used: usize,
        pub peak_job_memory_used: usize,
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        pub fn RegGetValueW(
            hkey: Hkey,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut c_void,
            size: *mut u32,
        ) -> i32;
    }

    #[link(name = "dwmapi")]
    unsafe extern "system" {
        pub fn DwmSetWindowAttribute(
            hwnd: isize,
            attribute: u32,
            value: *const c_void,
            size: u32,
        ) -> i32;
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        pub fn MessageBoxW(
            hwnd: isize,
            text: *const u16,
            caption: *const u16,
            box_type: u32,
        ) -> i32;
        pub fn EnumWindows(callback: extern "system" fn(isize, isize) -> i32, lparam: isize)
        -> i32;
        pub fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        pub fn IsWindowVisible(hwnd: isize) -> i32;
        pub fn IsIconic(hwnd: isize) -> i32;
        pub fn ShowWindow(hwnd: isize, command: i32) -> i32;
        pub fn BringWindowToTop(hwnd: isize) -> i32;
        pub fn SetForegroundWindow(hwnd: isize) -> i32;
        pub fn SetWindowPos(
            hwnd: isize,
            insert_after: isize,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            flags: u32,
        ) -> i32;
    }

    #[link(name = "ntdll")]
    unsafe extern "system" {
        pub fn RtlGetVersion(info: *mut OsVersionInfoW) -> i32;
    }

    #[repr(C)]
    pub struct OsVersionInfoW {
        pub size: u32,
        pub major: u32,
        pub minor: u32,
        pub build: u32,
        pub platform: u32,
        pub csd: [u16; 128],
    }
}

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
fn reg_binary(subkey: &str, value: &str) -> Option<Vec<u8>> {
    use std::ffi::c_void;
    let subkey = wide(subkey);
    let value = wide(value);
    let mut size = 64u32;
    let mut data = vec![0u8; size as usize];
    let mut kind = 0u32;
    let status = unsafe {
        ffi::RegGetValueW(
            ffi::HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            ffi::RRF_RT_REG_BINARY,
            &mut kind,
            data.as_mut_ptr() as *mut c_void,
            &mut size,
        )
    };
    if status != 0 {
        return None;
    }
    data.truncate(size as usize);
    Some(data)
}

#[cfg(windows)]
fn reg_dword(subkey: &str, value: &str) -> Option<u32> {
    use std::ffi::c_void;
    let subkey = wide(subkey);
    let value = wide(value);
    let mut data = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let mut kind = 0u32;
    let status = unsafe {
        ffi::RegGetValueW(
            ffi::HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            ffi::RRF_RT_REG_DWORD,
            &mut kind,
            &mut data as *mut u32 as *mut c_void,
            &mut size,
        )
    };
    (status == 0).then_some(data)
}

#[cfg(windows)]
fn windows_build() -> u32 {
    let mut info = ffi::OsVersionInfoW {
        size: std::mem::size_of::<ffi::OsVersionInfoW>() as u32,
        major: 0,
        minor: 0,
        build: 0,
        platform: 0,
        csd: [0; 128],
    };
    let status = unsafe { ffi::RtlGetVersion(&mut info) };
    if status == 0 { info.build } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::{abgr_to_rgb, display_version, window_title};

    #[cfg(windows)]
    #[test]
    fn instance_keys_follow_the_config_dir() {
        use std::path::Path;
        let a = super::instance_key(Path::new("C:/video-toolbox-instance-a"));
        let b = super::instance_key(Path::new("C:/video-toolbox-instance-b"));
        assert_ne!(a, b, "不同配置目录必须允许并存");
        assert_eq!(
            a,
            super::instance_key(Path::new("c:/VIDEO-TOOLBOX-instance-a")),
            "Windows 路径大小写不敏感"
        );
    }

    #[test]
    fn abgr_channels_map_to_rgb() {
        // 蓝色主题色、金色 (DWM 那份常是过期的旧色) 与另一种蓝。
        assert_eq!(abgr_to_rgb(0x00D47800), 0x0000_78D4);
        assert_eq!(abgr_to_rgb(0xFF00B9FF), 0x00FF_B900);
        assert_eq!(abgr_to_rgb(0xFFC06700), 0x0000_67C0);
    }

    #[cfg(windows)]
    #[test]
    fn releasing_the_instance_removes_the_pid_file() {
        let dir = std::env::temp_dir().join(format!(
            "video-toolbox-instance-pid-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let pid = dir.join("instance.pid");
        std::fs::write(&pid, b"1234").unwrap();

        super::release_instance_window(&dir);
        assert!(!pid.exists(), "退出时要删掉 PID 文件");
        // 重复调用无副作用。
        super::release_instance_window(&dir);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// FFI 结构一旦对齐错了，SetInformationJobObject 会静默失败，子进程照样成孤儿。
    #[cfg(all(windows, target_pointer_width = "64"))]
    #[test]
    fn job_object_struct_matches_the_win32_64bit_layout() {
        assert_eq!(
            std::mem::size_of::<super::ffi::JobExtendedLimitInformation>(),
            144
        );
    }

    #[test]
    fn display_version_drops_a_trailing_zero() {
        assert_eq!(display_version("1.1.0"), "1.1");
        assert_eq!(display_version("1.1.1"), "1.1.1", "末位不是 0 就整段保留");
        assert_eq!(
            display_version("1.0.0"),
            "1.0",
            "只省最后一位的 0，不连省两位"
        );
    }

    /// 标题是「程序名 + 一个英文空格 + 版本号」。程序名不带空格，所以从**最后一个**
    /// 空格切：切出来那一段必须正好是版本号。
    #[test]
    fn window_title_is_name_a_space_and_the_display_version() {
        let title = window_title();
        let (name, version) = title.rsplit_once(' ').expect("标题要有程序名与版本号两段");
        assert_eq!(name, "视频工具箱");
        assert_eq!(
            version,
            format!("v{}", display_version(env!("CARGO_PKG_VERSION"))),
        );
    }
}
