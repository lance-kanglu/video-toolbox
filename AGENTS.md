# AGENTS.md

面向编码代理的工作指令。用户文档在 [README.md](README.md)，内部设计与踩坑在 [docs/internals.md](docs/internals.md)。

## 快速开工

```bash
cargo run              # 编译并运行
cargo test             # 单元 / 假服务测试；6 条真实 E2E 默认 ignored
pwsh -NoProfile -File .\utils\check.ps1   # fmt + clippy + test + 版本一致性
```

## 代码结构

| 路径 | 内容 |
| --- | --- |
| `src/app.rs` | 应用外壳：顶栏、状态栏、页面枚举与共享的 `Config` / `WhisperService`；AppView 只剩 22 个字段 |
| `src/pages/*` | 四个页面状态：`InfoPageState` / `DownloadPageState` / `ConvertPageState` / `SettingsPageState`，各自持有控件与 render |
| `src/download.rs` | 下载编排、下载记录持久化、自研 HTTP 下载器与抖音兜底入口 |
| `src/providers/douyin.rs` | 抖音分享页 provider，只暴露 `fetch(url, cookies)` |
| `src/convert.rs` | 转换预设、ffmpeg 参数、批量执行与会话状态 |
| `src/session.rs` | `SessionCore` 与 `ProgressSignal`：任务编号、终止状态、UI 事件唤醒 |
| `src/net.rs` | host 解析、域名后缀匹配与日志脱敏 (URL 查询串 / 密钥) |
| `src/config.rs` / `src/logger.rs` | 配置 schema、原子写、日志轮转与脱敏 |
| `src/transcript.rs` | 时点转写：SRT / VTT / ASS 解析、`transcript.timed.json` 读写与模型时间轴格式 |
| `src/visual.rs` | 视觉校验抽帧：ffprobe 时长、ffmpeg 单帧抽取与临时帧目录 |
| `docs/internals.md` | 下载双轨、HTTP 下载器约束、依赖与体积审计 |

## 版本 bump

1. 改 `Cargo.toml` 的 `version`；README 的「当前版本」按「末位 0 省略」同步 (1.6.0 → v1.6)。
2. 在 `CHANGELOG.md` 加一条，README 的「更新说明」只保留最近两个版本。
3. 跑 `utils/check.ps1`，提交后打 tag `vX.Y`。

## 约束

- 不要给 release profile 加 `panic = "abort"`：下载与转换线程依赖 `catch_unwind`。
- `gpui-kit-skeuomorph` 按 `rev` 锁死；升级走 [docs/internals.md](docs/internals.md) 的三步，不要只跑 `cargo update`。
- 当前 Rust 工具链由 `rust-toolchain.toml` 固定，README 里的 Rust 版本与之同步；不维护 MSRV，`Cargo.toml` 不声明 `rust-version`，也不要再加 MSRV 检查。
- 日志与状态栏不得写入 API Key、cookies 值或 URL 查询参数；新错误文案先过 `net::redact_text`。
- `config.json` / `downloads.json` 有 schema 版本；改字段时递增版本并在迁移点处理旧文件。
  配置版本高于当前时本次运行只读，记录文件写回时保留原版本号，都不要降级写回。
- 下载队列是单任务产品设计，不要顺手改成并发；终止后会话保持到旧线程交回结果，别提前放行。
- 配置编辑走 `schedule_config_save` 的 400 毫秒防抖，连续输入只在停手后由状态栏提示一次。

## 构建细节与图标

组件库按 `rev` 锁定在 `Cargo.toml`；改库时先提交库，再把这里的 `rev` 更新到新提交。

首次编译要构建 wgpu 全家桶与整套下载依赖，耗时较长且没有输出，不是卡死；之后只改自身代码是秒级。

程序图标取仓库根目录的 `icon.ico`：`build.rs` 用 `winresource` 把它编进 exe 的资源段 (ID 1)，而 GPUI 注册窗口类时正好按 ID 1 取图标，所以 exe、标题栏与任务栏用的是同一张图。这一步需要 Windows SDK 的 `rc.exe` (MSVC 工具链默认带)，缺失时编译会直接报错并提示。

调试构建同样是 Windows 窗口子系统：双击与 `cargo run` 都不带控制台，代价是 `println!` 没有输出。程序内调用 `ffprobe` / `mediainfo` / `ffmpeg` / `Whisper-Server` 时一律带 `CREATE_NO_WINDOW`，不会闪黑窗口。

## 本地检查

提交前跑一次四项检查 (格式检查、Clippy、测试、Cargo.toml 与 README 的版本一致性)，逐项打印并按退出码汇总：

```powershell
pwsh -NoProfile -File .\utils\check.ps1
```

四项都会跑完再汇总，任意一项失败就以非 0 退出。**不装 pre-push hook**，由开发者手动执行。

## 打包与安装

日常开发只要 `cargo run`。要分发或本机安装时有两条路线，两者都装到 `%LocalAppData%\Programs\video-toolbox\`，并按询问创建桌面快捷方式「视频工具箱」：

- **NSIS 安装包**：`utils\build.ps1` 出 `dist\`，再跑 `nsis\build.ps1` 出单个 `Setup.exe`，控制面板有卸载项，支持 `/S` 静默安装；
- **压缩包 + 安装脚本**：`utils\drop.ps1` 把 `dist\` 压成 `Setup.7z`，调 `Gen-InstallScript3` 生成 `Setup.ps1` + `Setup.cmd`。

### NSIS 安装包

| 文件 | 作用 |
| --- | --- |
| `nsis\build.ps1` | 校验 `dist\` 与版本号、生成许可页 RTF、按需重做图标，调 `makensis` |
| `nsis\installer.nsi` | 安装 / 卸载脚本本体，显示名、安装目录与注册表键都在顶部参数块 |
| `nsis\make-icons.py` | 从 `icon.ico` 合成安装包与卸载程序图标 |
| `nsis\icons\*.ico` | 合成好的两枚图标，已提交，日常构建不重新生成 |

```powershell
# 在项目根目录：编译 → 生成安装包
pwsh -NoProfile -File .\utils\build.ps1
pwsh -NoProfile -File .\nsis\build.ps1
```

产物是 `dist\video-toolbox-<版本>-Setup.exe`，脚本末尾打印大小与 SHA256。`utils\build.ps1` 会把 `LICENSE` 一起放进 `dist\`，缺它时安装包脚本直接失败。

需要 NSIS 3 (`makensis.exe`)；`build.ps1` 依次在 `Path`、注册表 `HKLM\SOFTWARE\NSIS` / `WOW6432Node` 与常见安装路径里找。只有改了 `icon.ico` 或想重画徽标时才需要 Python 与 Pillow (`python nsis\make-icons.py`)，`nsis\.build\` 是构建中间产物，已在 `.gitignore` 里。

安装脚本的几条约定：覆盖安装先读注册表 `InstallLocation` 静默卸载旧版 (旧程序还在运行则中止并保留旧卸载程序)；卸载时先删 exe 探测占用，再询问是否删除 `%APPDATA%\video-toolbox\`，默认保留；安装目录只 `RMDir` 空目录，不用 `RMDir /r`。静默安装用 `Setup.exe /S /D=<目录>`，`/D` 必须是最后一个参数且路径不加引号。

### 压缩包安装脚本

| 脚本 | 作用 | 产物 |
| --- | --- | --- |
| `utils/build.ps1` | `cargo build --release`，把 exe 归拢到 `dist\`，并自检 PE 头 (GUI 子系统与图标资源) | `dist/video-toolbox.exe` |
| `utils/drop.ps1` | 压缩 `Setup.7z`，调 `Gen-InstallScript3` 生成安装脚本 | 桌面 `video-toolbox\` 下的 `Setup.7z` + `Setup.ps1` + `Setup.cmd` |
| `utils/install.ps1` | 依次执行前两者，再新窗口启动桌面上的 `Setup.cmd` | 同上，随后进入交互式安装 |

```powershell
# 在项目根目录：编译 → 打包 → 启动安装器
pwsh -NoProfile -File .\utils\install.ps1

# 也可以只做其中一步
pwsh -NoProfile -File .\utils\build.ps1
pwsh -NoProfile -File .\utils\drop.ps1
```

安装完成后，`%LocalAppData%\Programs\video-toolbox\video-toolbox.exe` 与桌面快捷方式「视频工具箱」都应存在，双击快捷方式即可启动。

发布 profile 在 `Cargo.toml`：`opt-level = "s"`、`lto = "thin"`、`codegen-units = 1`、`strip = "symbols"`；**不要加 `panic = "abort"`**，下载与转换线程依赖 `catch_unwind` 兜住 panic。本机实测 (Windows，3 次，启动到主窗口句柄可用)：默认 release 41.1 MB / 232~274 ms；当前 profile 27.9 MB / 239~259 ms，体积约降 32%，启动差异在测量噪声内。

> **注意：** `drop.ps1` 需要 `7za.exe` (实测 26.00) 或完整版 7-Zip，以及 `Gen-InstallScript3.exe` (实测 v3.3) 在 `Path` 上；三个脚本都存成 UTF-8 带 BOM，双击 `.ps1` 会被执行策略拦下，请从终端调用 —— 拿到安装包后，双击包里的 `Setup.cmd` 即可安装。

## 环境变量

| 变量 | 说明 |
| --- | --- |
| `FFMPEG` / `FFMPEG_PATH` | ffmpeg 可执行文件本身或它所在的目录 |
| `FFPROBE` / `FFPROBE_PATH` | ffprobe 可执行文件本身或它所在的目录 |
| `MEDIAINFO` / `MEDIAINFO_PATH` | mediainfo 可执行文件本身或它所在的目录 |
| `WHISPER_SERVER` / `WHISPER_SERVER_PATH` | Whisper-Server 可执行文件本身或它所在的目录 |
| `YT_DLP` / `YT_DLP_PATH` / `YTDLP` | yt-dlp 可执行文件本身或它所在的目录 |
| `NODE` / `NODE_HOME` | node 可执行文件本身或它所在的目录 |
| `VIDEO_TOOLBOX_THEME` | `light` / `dark`，强制启动主题，等同手动选过 |
| `VIDEO_TOOLBOX_PAGE` | `info` / `download` / `convert` / `settings`，指定启动页面 |
| `VIDEO_TOOLBOX_PINNED` | `1` / `0`，启动时直接置顶或明确取消置顶，供截图核对 |

## 界面核对

`utils/window_capture.py` 是静默抓图脚本 (PrintWindow，不抢前台)，改完界面可以逐页核对：

```bash
python utils/window_capture.py --launch-exe "target/debug/video-toolbox.exe" \
  --env VIDEO_TOOLBOX_THEME=dark --env VIDEO_TOOLBOX_PAGE=settings \
  --arg=--config-dir --arg=D:/temp/video-toolbox --kill --out "target/shots/settings-dark.png"
```

Mica 材质画在窗口背后，`PrintWindow` 抓不到；要核材质得用屏幕 `BitBlt`。

下载链路有一条真联网的端到端测试，默认忽略，要跑就把地址放进 `VIDEO_TOOLBOX_TEST_URL`；YouTube 这类需要登录态的站点再给一个 `VIDEO_TOOLBOX_TEST_COOKIES`：

```bash
VIDEO_TOOLBOX_TEST_URL="https://www.youtube.com/watch?v=R4004JF6Nlw" \
VIDEO_TOOLBOX_TEST_COOKIES="D:/temp/cookies.txt" \
VIDEO_TOOLBOX_TEST_ACTION=audio \
cargo test -- --ignored --test-threads=1 a_real_download_produces_a_record
```

`VIDEO_TOOLBOX_TEST_ACTION` 可取 `audio` (默认) / `video` / `summary`；`summary` 会真的拉起 Whisper-Server 转写，但没有 API Key 时会在总结这一步停下，正好用来核对转写产物。

转换链路有一条真实文件的端到端测试，默认忽略；指向一个带内封文本字幕的视频即可跑通探测、参数构造与字幕烧录：

```bash
VIDEO_TOOLBOX_TEST_MEDIA="D:/videos/sample.mkv" cargo test -- --ignored --test-threads=1 convert_a_real_video
```

## 端到端测试 (默认忽略)

仓库里共有 6 条真环境用例，全部带 `#[ignore]`，默认的 `cargo test` 不会执行。它们会写固定的临时目录，还共用日志单例，**建议加 `--test-threads=1` 逐条跑**，避免并行时互相抢目录与日志。

| 用例 (过滤词) | 环境变量 | 产物核对点 |
| --- | --- | --- |
| `analyze_a_real_media_file` | `VIDEO_TOOLBOX_TEST_MEDIA` | 只读素材；加 `--nocapture` 打印归一化后的 `MediaEntry` |
| `convert_a_real_video_with_the_last_subtitle` | `VIDEO_TOOLBOX_TEST_MEDIA` (素材需带内封文本字幕) | `%TEMP%\video-toolbox-convert-test\` 下的 `..._结果.mp4` 非空；回显含 `-vf` 与 `完成：` |
| `a_real_download_produces_a_record` | `VIDEO_TOOLBOX_TEST_URL`，可选 `VIDEO_TOOLBOX_TEST_COOKIES` 与 `VIDEO_TOOLBOX_TEST_ACTION` | `%TEMP%\video-toolbox-e2e\downloads\<标题>\` 下的视频 / 音频；日志在 `%TEMP%\video-toolbox-e2e\logs\video-toolbox.log` |
| `a_real_download_uses_the_selected_online_subtitle` | `VIDEO_TOOLBOX_TEST_URL`，需要 `VIDEO_TOOLBOX_TEST_COOKIES` | 检测并选中文在线字幕，用字幕替代 Whisper；`%TEMP%\video-toolbox-e2e-online-subtitle\downloads\<标题>\` 下存在音频、`subtitle.*`、`transcript.txt` 与 `summary.md` |
| `a_real_redownload_writes_the_audio_back` | `VIDEO_TOOLBOX_TEST_URL`，可选 cookies | `%TEMP%\video-toolbox-e2e-redownload\record\audio.*` 存在，记录 id 不变 |
| `a_real_redownload_writes_the_video_back` | `VIDEO_TOOLBOX_TEST_URL`，可选 cookies | `%TEMP%\video-toolbox-e2e-redownload-video\record\video.mp4` 存在，记录 id 不变 |

```bash
# 分析 / 转换：指向一个带内封文本字幕的视频
VIDEO_TOOLBOX_TEST_MEDIA="D:/videos/sample.mkv" cargo test -- --ignored --test-threads=1 analyze_a_real_media_file
VIDEO_TOOLBOX_TEST_MEDIA="D:/videos/sample.mkv" cargo test -- --ignored --test-threads=1 convert_a_real_video

# 下载：真实 URL；YouTube 这类要登录态的站点再加 cookies.txt
VIDEO_TOOLBOX_TEST_URL="https://www.youtube.com/watch?v=R4004JF6Nlw" \
VIDEO_TOOLBOX_TEST_COOKIES="D:/temp/cookies.txt" \
VIDEO_TOOLBOX_TEST_ACTION=audio \
cargo test -- --ignored --test-threads=1 a_real_download_produces_a_record

# 补下视频 / 音频：换同一个 URL 再跑两条
VIDEO_TOOLBOX_TEST_URL="https://www.youtube.com/watch?v=R4004JF6Nlw" cargo test -- --ignored --test-threads=1 a_real_redownload_writes_the_audio_back
VIDEO_TOOLBOX_TEST_URL="https://www.youtube.com/watch?v=R4004JF6Nlw" cargo test -- --ignored --test-threads=1 a_real_redownload_writes_the_video_back
```

> **注意：** 下载类用例会真的联网并调用 yt-dlp / ffmpeg；首次运行时可能先把 yt-dlp 与 ffmpeg 下载到配置目录的 `bin\` 下。转换用例要求素材里至少有一条 SRT / ASS 文本字幕，否则会直接断言「测试素材没有内封软字幕」。
