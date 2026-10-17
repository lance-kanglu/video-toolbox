r"""静默抓取 Windows GUI 程序的窗口截图 (PrintWindow，不抢前台)。纯标准库。

用法：
  python window_capture.py --process App.exe --out shot.png              # 抓主窗口
  python window_capture.py --process App.exe --title "设置" --out s.png  # 按标题抓某个窗口
  python window_capture.py --process App.exe --list                      # 只列出全部顶层窗口
  python window_capture.py --launch-exe dist\App.exe --kill --out s.png  # 启动 → 抓图 → 关闭
  python window_capture.py --launch-exe target/debug/App.exe       --env APP_PAGE=settings --delay 2 --kill --out shots/s.png         # 带环境变量、等异步数据

本副本来自 windows-window-capture 技能的参考实现，额外加了 --env / --arg / --delay：
--env 给被测程序加环境变量，--arg 传命令行参数，--delay 在窗口出现后再等几秒。

关键行为 (为什么这样做见同目录的 SKILL.md)：
1. 先声明 PER_MONITOR_AWARE_V2 DPI 感知再碰窗口，否则高 DPI 缩放下拿到的是被
   系统虚拟化过的坐标与位图，窗口看上去只有实际的一半大；
2. PrintWindow + PW_RENDERFULLCONTENT：不抢前台、不注入任何输入，D3D 窗口也能抓，
   用户正在用电脑时也能安静抓图；
3. 按映像名 (Toolhelp32) 找 PID、EnumWindows 按标题找窗口，调试控制台
   (ConsoleWindowClass) 顺手藏掉；
4. 最小化的窗口抓不到内容：直接报错，不存一张空图冒充结果；
5. 窗口标题出现 ≠ 首帧已画完：客户区可能整块还是黑的，轮询到画出内容再存盘
   (见 client_is_blank 的注释)；
6. --kill 的语义是「跑完就关」：失败路径 (没找到窗口 / 窗口被最小化) 与 --list
   同样照办，免得留下实例连累下一次抓图。
"""

from __future__ import annotations

import os
import argparse
import ctypes
import struct
import subprocess
import sys
import time
import zlib
from ctypes import wintypes
from pathlib import Path

user32 = ctypes.WinDLL("user32", use_last_error=True)
gdi32 = ctypes.WinDLL("gdi32", use_last_error=True)
kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

PW_RENDERFULLCONTENT = 2
DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = -4
TH32CS_SNAPPROCESS = 0x2
WM_CLOSE = 0x0010
SW_HIDE = 0

# 判「客户区还没画」的阈值与等待上限 (见 client_is_blank)。
BLANK_LEVEL = 0x10
PAINT_TIMEOUT = 10.0
PAINT_POLL = 0.3


class RECT(ctypes.Structure):
    _fields_ = [
        ("left", ctypes.c_long),
        ("top", ctypes.c_long),
        ("right", ctypes.c_long),
        ("bottom", ctypes.c_long),
    ]


class BITMAPINFOHEADER(ctypes.Structure):
    _fields_ = [
        ("biSize", ctypes.c_uint32),
        ("biWidth", ctypes.c_int32),
        ("biHeight", ctypes.c_int32),
        ("biPlanes", ctypes.c_uint16),
        ("biBitCount", ctypes.c_uint16),
        ("biCompression", ctypes.c_uint32),
        ("biSizeImage", ctypes.c_uint32),
        ("biXPelsPerMeter", ctypes.c_int32),
        ("biYPelsPerMeter", ctypes.c_int32),
        ("biClrUsed", ctypes.c_uint32),
        ("biClrImportant", ctypes.c_uint32),
    ]


class BITMAPINFO(ctypes.Structure):
    _fields_ = [("bmiHeader", BITMAPINFOHEADER), ("bmiColors", ctypes.c_uint32 * 3)]


class PROCESSENTRY32W(ctypes.Structure):
    _fields_ = [
        ("dwSize", ctypes.c_uint32),
        ("cntUsage", ctypes.c_uint32),
        ("th32ProcessID", ctypes.c_uint32),
        ("th32DefaultHeapID", ctypes.POINTER(ctypes.c_ulong)),
        ("th32ModuleID", ctypes.c_uint32),
        ("cntThreads", ctypes.c_uint32),
        ("th32ParentProcessID", ctypes.c_uint32),
        ("pcPriClassBase", ctypes.c_long),
        ("dwFlags", ctypes.c_uint32),
        ("szExeFile", wintypes.WCHAR * 260),
    ]


WNDENUMPROC = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)


def declare_dpi_awareness() -> None:
    # 必须在任何窗口操作之前：这是整台进程的属性，晚了就被虚拟化坐标。
    user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2))


def normalize_image(name: str) -> str:
    """Toolhelp 给的映像名带 .exe；调用方按习惯省略时补上。"""
    image = Path(name).name
    return image if image.lower().endswith(".exe") else image + ".exe"


def pids_by_image_name(image: str) -> list[int]:
    """按 exe 名找进程 (如 App.exe)，返回全部匹配的 PID。"""
    image = image.lower()
    snap = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    if snap == wintypes.HANDLE(-1).value:
        return []
    try:
        entry = PROCESSENTRY32W()
        entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
        pids = []
        ok = kernel32.Process32FirstW(snap, ctypes.byref(entry))
        while ok:
            if entry.szExeFile.lower() == image:
                pids.append(entry.th32ProcessID)
            ok = kernel32.Process32NextW(snap, ctypes.byref(entry))
        return pids
    finally:
        kernel32.CloseHandle(snap)


def enum_windows_of(pids: set[int]) -> tuple[list[tuple[int, str, str]], list[int]]:
    """枚举这些进程的可见顶层窗口，返回 (窗口列表, 控制台窗口句柄列表)。"""
    windows: list[tuple[int, str, str]] = []
    consoles: list[int] = []

    @WNDENUMPROC
    def on_window(hwnd, _lparam):
        owner = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value not in pids or not user32.IsWindowVisible(hwnd):
            return True
        cls = ctypes.create_unicode_buffer(256)
        user32.GetClassNameW(hwnd, cls, 256)
        title = ctypes.create_unicode_buffer(512)
        user32.GetWindowTextW(hwnd, title, 512)
        if cls.value == "ConsoleWindowClass":
            consoles.append(hwnd)
        else:
            windows.append((hwnd, title.value, cls.value))
        return True

    user32.EnumWindows(on_window, 0)
    return windows, consoles


def capture_window(hwnd: int) -> tuple[int, int, bytes]:
    """PrintWindow 抓窗口位图，返回 (宽, 高, BGRA 像素)。不抢前台。"""
    rect = RECT()
    if not user32.GetWindowRect(hwnd, ctypes.byref(rect)):
        raise OSError("GetWindowRect 失败")
    w, h = rect.right - rect.left, rect.bottom - rect.top
    if w <= 0 or h <= 0:
        raise RuntimeError(f"窗口尺寸异常: {w}x{h}")

    hdc = user32.GetWindowDC(hwnd)
    mem = gdi32.CreateCompatibleDC(hdc)
    bmi = BITMAPINFO()
    bmi.bmiHeader.biSize = ctypes.sizeof(BITMAPINFOHEADER)
    bmi.bmiHeader.biWidth = w
    bmi.bmiHeader.biHeight = -h  # 负高度 = 自上而下的行序
    bmi.bmiHeader.biPlanes = 1
    bmi.bmiHeader.biBitCount = 32
    bmi.bmiHeader.biCompression = 0  # BI_RGB
    bits = ctypes.c_void_p()
    dib = gdi32.CreateDIBSection(mem, ctypes.byref(bmi), 0, ctypes.byref(bits), None, 0)
    if not dib or not bits:
        raise OSError("CreateDIBSection 失败")
    old = gdi32.SelectObject(mem, dib)
    try:
        if not user32.PrintWindow(hwnd, mem, PW_RENDERFULLCONTENT):
            raise OSError("PrintWindow 失败")
        pixels = ctypes.string_at(bits, w * h * 4)
    finally:
        gdi32.SelectObject(mem, old)
        gdi32.DeleteObject(dib)
        gdi32.DeleteDC(mem)
        user32.ReleaseDC(hwnd, hdc)
    return w, h, pixels


def client_is_blank(w: int, h: int, bgra: bytes) -> bool:
    """客户区是不是还没画出来 (取中间一整行，三通道全接近黑)。

    只看 B/G/R 三个通道：GDI 给的 alpha 不可靠，黑像素的 alpha 也常常是 0xFF，
    把它算进来会让「还没画完的黑图」通过检查。只扫一小段前缀也不行 —— 窗口可能
    只画了一部分，要看整行。
    """
    start = (h // 2) * w * 4
    row = bgra[start : start + w * 4]
    return max(row[0::4] + row[1::4] + row[2::4]) < BLANK_LEVEL


def capture_until_painted(hwnd: int) -> tuple[int, int, bytes, bool]:
    """轮询抓图，直到客户区画出内容。

    窗口标题出现不等于首帧已经画完：刚创建 / 冷启动时客户区可能整块还是黑的，
    而 PrintWindow 照样返回成功、PNG 也能正常写出 (只是文件特别小)。返回
    (宽, 高, 像素, 是否画出了内容)，超时没画出内容时最后一张也带回来，由调用方
    决定怎么提示。
    """
    deadline = time.monotonic() + PAINT_TIMEOUT
    while True:
        w, h, pixels = capture_window(hwnd)
        if not client_is_blank(w, h, pixels):
            return w, h, pixels, True
        if time.monotonic() >= deadline:
            return w, h, pixels, False
        time.sleep(PAINT_POLL)


def write_png(path: Path, w: int, h: int, bgra: bytes) -> None:
    """把 32 位 BGRA 像素写成 PNG (colortype 6)。纯标准库。"""
    def chunk(tag: bytes, data: bytes) -> bytes:
        return (
            struct.pack(">I", len(data))
            + tag
            + data
            + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        )

    stride = w * 4
    rows = bytearray()
    for y in range(h):
        start, end = y * stride, (y + 1) * stride
        row = bytearray(bgra[start:end])
        # GDI 的行序是 BGRA，PNG 要 RGBA：R/B 两列用切片交换，别逐像素循环。
        row[0::4], row[2::4] = bgra[start + 2 : end : 4], bgra[start:end:4]
        row[3::4] = b"\xff" * w  # GDI 给的 alpha 不可靠，一律不透明
        rows += b"\x00" + row  # 每行前的 filter 字节：0 = 不过滤
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    payload = (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(bytes(rows), 6))
        + chunk(b"IEND", b"")
    )
    path.write_bytes(payload)


def close_process(image: str, pids: list[int]) -> None:
    """先礼后兵：给全部顶层窗口发 WM_CLOSE，两秒后还活着就 taskkill。"""
    windows, _ = enum_windows_of(set(pids))
    for hwnd, _title, _cls in windows:
        user32.PostMessageW(hwnd, WM_CLOSE, 0, 0)
    deadline = time.monotonic() + 2.0
    while time.monotonic() < deadline:
        if not pids_by_image_name(image):
            return
        time.sleep(0.1)
    for pid in pids:
        subprocess.run(["taskkill", "/PID", str(pid), "/F"], capture_output=True)


def pick_window(windows: list[tuple[int, str, str]], title: str | None) -> int:
    """按精确标题挑窗口；没给标题就取第一个有标题的非控制台窗口 (通常是主窗口)。"""
    if title is not None:
        for hwnd, window_title, _cls in windows:
            if window_title == title:
                return hwnd
        return 0
    # 自动挑的时候优先跳过被最小化的窗口：同名旧实例往往还挂着一个最小化的窗口，
    # 按 Z 序挑到它就只会得到「窗口被最小化了」的假失败 (实测踩过)。
    for hwnd, window_title, _cls in windows:
        if window_title and not user32.IsIconic(hwnd):
            return hwnd
    for hwnd, window_title, _cls in windows:
        if window_title:
            return hwnd
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="静默抓取 Windows 窗口截图 (PrintWindow，不抢前台)")
    parser.add_argument("--process", help="进程映像名 (App.exe 或 App)，--launch-exe 缺省时可省")
    parser.add_argument("--title", help="要抓的窗口标题 (精确匹配)；缺省抓主窗口")
    parser.add_argument("--out", default="window.png", help="输出 PNG 路径")
    parser.add_argument("--launch-exe", help="进程未运行时用它启动 (抓由它引起的进程)")
    parser.add_argument("--kill", action="store_true", help="抓完关闭程序 (先 WM_CLOSE 后 taskkill)")
    parser.add_argument("--list", action="store_true", help="只列出该进程的顶层窗口，不抓图")
    parser.add_argument("--env", action="append", metavar="KEY=VALUE", help="启动时附加的环境变量 (可重复)")
    parser.add_argument("--arg", action="append", metavar="ARG", help="启动时附加的命令行参数 (可重复)")
    parser.add_argument("--delay", type=float, default=0.0, help="窗口出现后再等几秒 (等异步数据)")
    args = parser.parse_args()

    declare_dpi_awareness()

    if not args.process and not args.launch_exe:
        parser.error("--process 与 --launch-exe 至少给一个")
    image = normalize_image(args.process or args.launch_exe)

    pids = pids_by_image_name(image)
    if not pids:
        if not args.launch_exe:
            print(f"进程 {image} 未运行；用 --launch-exe 先启动，或先手动启动程序", file=sys.stderr)
            return 1
        exe = Path(args.launch_exe)
        if not exe.is_file():
            print(f"找不到 {exe}", file=sys.stderr)
            return 1
        child_env = dict(os.environ)
        for entry in args.env or []:
            key, _, value = entry.partition("=")
            child_env[key] = value
        subprocess.Popen(
            [str(exe), *(args.arg or [])],
            cwd=str(exe.parent.resolve()),
            env=child_env,
        )
        for _ in range(24):
            time.sleep(0.5)
            pids = pids_by_image_name(image)
            if pids:
                break
        if not pids:
            print("启动后 12 秒内没找到进程", file=sys.stderr)
            return 1

    # 等目标窗口出现 (冷启动可能要几秒)。
    windows: list[tuple[int, str, str]] = []
    deadline = time.monotonic() + 15.0
    while time.monotonic() < deadline:
        windows, consoles = enum_windows_of(set(pids))
        if pick_window(windows, args.title):
            break
        time.sleep(0.3)
    for console in consoles:
        user32.ShowWindow(console, SW_HIDE)

    def bail(message: str) -> int:
        """早退也要收尾：--kill 的语义是「跑完就关」，失败路径同样算跑完。

        否则「启动 → 报错退出」会留下一个实例，下一次抓图可能挑到它
        (实测：上一次留下的实例正好是最小化的，下一次直接报「窗口被最小化了」)。
        """
        print(message, file=sys.stderr)
        if args.kill:
            close_process(image, pids)
            print("已按 --kill 收尾关闭进程", file=sys.stderr)
        return 1

    if args.list:
        for hwnd, title, cls in windows:
            print(f"hwnd={hwnd:#x}  class={cls}  title={title!r}")
        if args.kill:
            close_process(image, pids)
        return 0

    hwnd = pick_window(windows, args.title)
    if not hwnd:
        names = " / ".join(t or "(无标题)" for _h, t, _c in windows) or "(无)"
        wanted = args.title or "主窗口"
        return bail(f"没有找到「{wanted}」对应的窗口 (当前有：{names})")

    if user32.IsIconic(hwnd):
        return bail("目标窗口被最小化了，先还原再抓 (最小化窗口抓不到内容)")
    if args.delay > 0:
        time.sleep(args.delay)

    w, h, pixels, painted = capture_until_painted(hwnd)
    out = Path(args.out)
    write_png(out, w, h, pixels)
    title = next((t for h2, t, _c in windows if h2 == hwnd), "")
    print(f"窗口「{title}」{w}x{h} (物理像素) → {out} ({out.stat().st_size} 字节)")
    if not painted:
        # 全黑的界面本身可能是合法的，所以照常存盘，只是明确提醒一句。
        print(
            f"注意：等了 {PAINT_TIMEOUT:.0f} 秒客户区仍整块是黑的，首帧可能还没画完"
            " (图已存盘，别当成核对结果)",
            file=sys.stderr,
        )

    if args.kill:
        close_process(image, pids)
    return 0


if __name__ == "__main__":
    sys.exit(main())
