# video-toolbox

视频工具箱：把视频文件拖进窗口即可读取容器类型、视频流编码、分辨率与色深、音频流编码、采样率与码率；也可以填一个 B 站 / YouTube / 抖音链接，走 **yt-dlp 下载 → Whisper 本地转写 → AI 模型总结** 这条链路，并把每次下载的四个文件统一管理起来；还可以把视频转成 MP4，**ffmpeg 压制 → 内封字幕烧录**，逐文件显示进度、速度与剩余时间。

> 当前版本：**v1.5.3** (版本号以 `Cargo.toml` 为准)
>
> 内部设计、下载双轨决策与踩坑档案见 [docs/internals.md](docs/internals.md)。

## 部署流程

### 依赖说明

| 程序 | 版本 | 说明 |
| --- | :-: | --- |
| Rust | MSRV ≥1.95 | 当前依赖树 (gpui-pre) 需要 1.95；`rust-toolchain.toml` 另外把发布工具链固定为 1.96.1 |
| gpui-kit | 0.7.3 | 唯一直接 GUI 依赖，带出 gpui / gpui-base / gpui-component / assets |
| gpui-kit-skeuomorph | 0.2.1 | 拟物样式与逐实例组件库，`Cargo.toml` 按 rev 锁定远端最新提交 |
| FFmpeg | ≥4.4 | 提供 `ffprobe` 与 `ffmpeg`；下载合流、转换压制与字幕烧录都用它 (AV1 预设需要带 `libsvtav1` 的构建) |
| MediaInfo | ≥24.01 | 兜底分析工具；也可在设置界面手动指定 |
| Whisper-Server | ≥1.1 | 本地语音转文字服务；转写与总结时由程序按需拉起 |
| yt-dlp | — | 首次下载时由 `yt-dlp` crate 自动装到配置目录的 `bin` 下；程序不自动升级，升级方式见「常见问题」 |
| Node.js | ≥22 | yt-dlp 解 YouTube 签名用的 JS 运行时；设置里解析到的路径会通过 `--js-runtimes` 交给 yt-dlp |
| 7-Zip | ≥26.00 | 打包时压 `Setup.7z`、安装时解压；`7za.exe` 在 `Path` 上，或用完整版 7-Zip 的 `7z.exe` |
| Gen-InstallScript3 | ≥3.2 | 生成 `Setup.ps1` 与 `Setup.cmd` 安装器，实测 v3.3 |
| PowerShell | 5.1 | 运行 `utils\` 下的检查脚本、三个打包脚本与生成的安装器，Windows 10 及以上自带 |

7-Zip / Gen-InstallScript3 / PowerShell 只在打包分发时需要，`cargo run` 不需要。

`FFprobe` / `MediaInfo` / `Whisper-Server` 都可以在设置界面手动指定；`ffmpeg` 与 `yt-dlp` 缺哪个由 `yt-dlp` crate 自己补。`Node.js` 没装也不会挡住下载链路，只是 YouTube 的部分格式会取不到。

### 具体步骤

```bash
# 1. 编译 (首次会拉取 Cargo.toml 里锁定的组件库提交)
cargo build
# 2. 运行
cargo run
```

组件库按 `rev` 锁定在 `Cargo.toml`；改库时先提交库，再把这里的 `rev` 更新到新提交。

`rust-toolchain.toml` 把发布工具链固定为 1.96.1，`Cargo.toml` 的 `rust-version = "1.95"` 是 MSRV (最低支持版本)。验证 MSRV 时先 `rustup toolchain install 1.95`，再执行 `cargo +1.95 check --all-targets` (实测通过)；新机器直接 `cargo build` 会按 `rust-toolchain.toml` 装好固定版本，不会跟着 stable 漂移。

首次编译要构建 wgpu 全家桶与整套下载依赖，耗时较长且没有输出，不是卡死；之后只改自身代码是秒级。

程序图标取仓库根目录的 `icon.ico`：`build.rs` 用 `winresource` 把它编进 exe 的资源段 (ID 1)，而 GPUI 注册窗口类时正好按 ID 1 取图标，所以 exe、标题栏与任务栏用的是同一张图。这一步需要 Windows SDK 的 `rc.exe` (MSVC 工具链默认带)，缺失时编译会直接报错并提示。

调试构建同样是 Windows 窗口子系统：双击与 `cargo run` 都不带控制台，代价是 `println!` 没有输出。程序内调用 `ffprobe` / `mediainfo` / `ffmpeg` / `Whisper-Server` 时一律带 `CREATE_NO_WINDOW`，不会闪黑窗口。

### 本地检查

提交前跑一次四项检查 (格式检查、Clippy、测试、Cargo.toml 与 README 的版本一致性)，逐项打印并按退出码汇总：

```powershell
pwsh -NoProfile -File .\utils\check.ps1
```

四项都会跑完再汇总，任意一项失败就以非 0 退出。**不装 pre-push hook**，由开发者手动执行。

### 打包与安装

日常开发只要 `cargo run`；要分发或本机安装时用 `utils/` 下的三个 PowerShell 脚本。产物是「压缩包 + 安装器脚本」共三件 (安装器本身是 `Setup.ps1` 本体加 `Setup.cmd` 启动层)：安装器把程序装到 `%LocalAppData%\Programs\video-toolbox\`，并按询问创建桌面快捷方式「视频工具箱」。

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

## 使用说明

### 窗口与主题

- 启动窗口 1024 × 640，最小 600 × 400，启动时水平垂直居中；
- 窗口标题是「视频工具箱 v1.5.3」：程序名后跟一个空格与版本号 (取 `Cargo.toml` 的 `version`，末位为 0 则省略)；
- 启动时读取系统浅 / 深色并跟随；顶栏右侧「浅色 | 深色」可手动切换，手动选过之后本次运行不再跟随系统；
- 顶栏页面导航组右侧是折叠开关：`panel-left-dashed` 按下后收起「下载 / 转换 / 设置」三页的左侧导航栏，图标换成 `panel-left`；再按一次恢复。信息页没有左侧导航，开关在那里禁用；右栏的等分控件宽度会跟着重排；
- 顶栏「浅色 | 深色」左侧是置顶开关：按下后窗口保持在其他窗口之上，按钮原位换成 `pin-off` 图标；再按一次取消置顶，换回 `pin` 图标。状态栏回报「窗口已置顶 / 已取消置顶」，系统没接受请求时按钮保持原状；
- 启动时读取系统主题色并写成 primary 颜色；表格 / 列表的选中底色与右击聚焦边框也从它推导 (底色 20%、边框 30%)；
- 顶栏下边与状态栏上边各有一条 1px 分隔线；状态栏左侧是操作提示，右侧只显示「共 N 条」；浅色模式下状态栏文字固定 `#333333`；
- 顶栏与状态栏透出 Windows 11 的 Mica 系统材质 (build 22621 起)，内容区保持不透明 (深色主体区固定 `#0f0f0f`)；系统不支持时整窗退回不透明底色。

### 信息界面

1. 把视频文件拖到表格区域，或点表格上方的「选择文件」；仅识别视频文件 (按扩展名判定)；
2. 每个文件在后台调用 `ffprobe`，失败或缺失时回退 `mediainfo`；
3. 表格显示文件名、容器类型、视频流编码、分辨率与色深、音频流编码、采样率与码率，高度跟随窗口剩余空间；点击表头右侧的排序图标可以在降序 / 升序 / 原始顺序之间切换；拖动表头分隔线可以调整列宽，刷新后保持；
4. 在表格条目上右击，菜单依次是「打开目录」「复制信息标签」，一条分隔线之后是「删除条目」。信息标签形如 `1080p HEVC-10bit AAC`，多条音轨用 ` + ` 连接，没有视频轨时是 `N/A N/A AAC`。「打开目录」在资源管理器里定位到这一行的源文件；菜单项不带图标，「删除条目」用主题的语义色 (danger) 标出，并单独用分隔线隔开；
5. 视频分析标题下方是「选择文件」，打开文件对话框添加视频；表格下方左侧是「全部复制」与「清空列表」，右侧是「撤销操作」：前者把当前各条信息标签去重后逐行写入剪贴板，清空移除全部结果，撤销可以回退一次删除条目或一次清空。

「采样率与码率」取第一条音轨的采样率与音频码率，例如 `48 kHz · 640 kb/s`。

码率先取 ffprobe 的 `bit_rate`，其次取 Matroska 的 `BPS` 标签，最后用 mediainfo 补缺；容器头里根本没有记录码率时 (例如 ffmpeg 封装的 MKV)，这一栏只显示采样率。

### 下载界面

左侧是与设置页同款的「下载导航」，三节分别是下载视频、总结预览与下载管理，点导航项会把右栏滚到对应一节。

1. 在「视频链接」里粘贴链接，也可以点输入框右侧的「粘贴」从剪贴板取第一条 http(s) 链接；输入框有内容时右侧会出现一个小叉，点一下即可清空；YouTube 需要登录态的视频与全部抖音链接，在「cookies.txt 路径」里填 Netscape 格式的 cookies 文件 (右侧「浏览」可直接选文件)；抖音的 web 详情接口会被反爬拦截，程序会自动改用移动分享页兜底；
2. 「执行操作」四选一：**仅完整下载 / 仅下载音频 / 下载音频并总结 / 完整下载并总结**，默认停在「下载音频并总结」；「画质」四选一：**最佳画质 / 1080p / 720p / 480p**，只影响视频流，只剩音视频合流格式时按源文件保存；
3. 按「开始」后进度条才出现，依次走过下载、合成、转写、总结；任务进行中「开始」禁用、「终止」可用，空闲时反过来；「重置」清空两个输入框，并把执行操作恢复默认项；右上角的「终止」会停掉当前任务，进度条随即消失；任务完成或失败后进度条也会自动消失；终止后后台线程可能还在转写 / 总结，收尾期间「开始」保持禁用，收下部分记录后才恢复；
4. 下载完成的文件按视频标题分目录存放，一个视频一个文件夹：

   | 文件 | 说明 |
   | --- | --- |
   | `video.mp4` | 完整视频；仅在选了「完整下载」时存在。有单独的流时由 ffmpeg 合成，只剩合流格式时就是原样的合流文件 |
   | `audio.<ext>` | 纯音频流，保留原容器扩展名 (常见为 `m4a`) |
   | `transcript.txt` | Whisper 转写出的纯文本 |
   | `summary.md` | AI 生成的 Markdown 总结 |

5. 「总结预览」渲染最近一次生成的总结：首行是一级标题 (`#` 开头) 时丢掉它，普通首行原样保留；正文与列表用 `text_sm`，二级标题用 `text_base`，三级及之后的标题回到 `text_sm`；高度随内容增长，最矮与空态一致；空态是一个居中的文档图标 (与数据表格空态的观感一致，图标取自 `FileText`)；只在有内容时才能右击，菜单里「重置预览」把预览区恢复成空态，磁盘上的 `summary.md` 不动；
6. 「下载管理」表格列出历史记录，`视频 / 音频 / 转写 / 总结` 四列按磁盘上文件是否还在显示「存在」或「缺失」。右击记录的菜单：
   - 「打开链接」用系统默认浏览器打开这条记录当初下载的视频地址，排在菜单最上面；
   - 「打开目录」在资源管理器里定位到这条记录的目录；
   - 「预览总结」把这条记录的 `summary.md` 渲染到上面的总结预览区；
   - 缺少视频时出现「重新下载视频」，缺少音频时出现「重新下载音频」：沿用记录里的链接与 `cookies.txt`，写回原来的目录，音频视频各自单独补，不重跑转写与总结；
   - 缺少转写时出现「重新转写」，缺少总结时出现「重新总结」(转写也缺就先补转写)；四个补做入口与下载共用同一个进度条与「终止」；
   - 「删除记录」只删记录，磁盘上的文件保留，它与上面的项之间有一条分隔线。

> **注意：** 有单独的流时，视频与音频分别下载后再用 ffmpeg 合流，所以「仅完整下载」也会临时下载音频流；合成完成后中间文件会被删掉。YouTube 只剩音视频合流格式时直接保存合流文件，音频从它里面抽出来。

> **注意：** yt-dlp 的抖音提取器目前会被 web 详情接口的 403 挡住，即使 cookies 完整也会报 `Fresh cookies ... are needed`。程序会自动改走移动分享页 `iesdouyin.com/share/video/<id>`，从 `_ROUTER_DATA` 里取出视频地址与标题；分享页只提供合流格式，所以抖音的「仅完整下载」与「完整下载并总结」保存的是含音轨的 `video.mp4`，音频任务再由 ffmpeg 抽出 `audio.m4a`。这条兜底仍需要 cookies.txt。

> **提示：** 下载管理表格是固定高度，总结预览随内容长高，整页可以上下滚动；下载记录的 `downloads.json` 放在配置目录里，重启后仍然在。

### 转换界面

左侧是与下载、设置页同款的「转换导航」，四节分别是输入视频、转换预设、输出选项与命令回显，点导航项会把右栏滚到对应一节。

1. 把视频文件拖到「输入视频」的表格区域，或点上方的「选择文件」；每个文件在后台用 `ffprobe` 读取时长与内封软字幕；
2. 表格六列：文件名、字幕、状态、进度、速度、剩余时间。「字幕」是每行独立的下拉菜单，选项按文件里的字幕流顺序排列，默认选第一条；有软字幕时最后一项是「关闭」，选它则转换时不烧录字幕；文件没有软字幕时下拉菜单禁用并显示「无字幕」；转换进行中，字幕下拉菜单也一并禁用；
3. 「转换预设」参考 Batch-Encode，提供三档：

   | 预设 | 编码器 | CRF 默认 | 速度默认 | 像素格式默认 | 额外参数 |
   | --- | --- | :-: | --- | --- | --- |
   | SVT-AV1 压制 | `libsvtav1` | 30 (0 ~ 63) | 7 (0 ~ 13) | 10 位 `yuv420p10le` | `-g 240` |
   | H.264 压制 | `libx264` | 23 (0 ~ 51) | medium | 8 位 `yuv420p` | — |
   | H.265 压制 | `libx265` | 26 (0 ~ 51) | medium | 8 位 `yuv420p` | `-tag:v hvc1` |

   切换预设会把 CRF、编码速度与像素格式重置为该预设的默认值；音频可选 AAC 重编码 (码率默认 `128k`) 或复制原音轨；`+faststart` 固定开启；
4. 「输出目录」默认是设置页的转换保存目录；勾选「输出到源目录」后，输入框换成第一条视频所在目录并禁用，「浏览」也一并禁用；取消勾选会恢复勾选前的路径并重新启用；转换进行中，这个复选框、输入框与「浏览」都禁用；
5. 「开始」按当前预设与每行选中的字幕逐一转换，输出 `<源文件名>_结果.mp4`；目标已存在时该行标记「已存在，跳过」；「暂停」会让当前文件跑完再停下，点下后按钮立即禁用，剩余文件保持等待，之后可再次「开始」继续；「中止」会杀掉当前 ffmpeg 并把剩余文件标记为「已中止」；
6. 转换进行中「开始」与预设区的全部控件禁用，「暂停」「中止」可用，表格右键的「移除条目」也显示为禁用，并且不能再拖入新视频或点「选择文件」添加 (输入视频下方的文案会提示)；空闲时「开始」可用、「暂停」「中止」禁用；暂停或中止后再次「开始」时，已经完成的文件不会重跑；
7. 转换过程中每行实时显示进度、速度 (`1.23x`) 与剩余时间；进度条用组件库的 `ThemeProgress`，进度很小时按圆点绘制，左端不会退化成方角；「命令回显」用等宽字体显示 ffmpeg 命令行与 stderr，高度随回显内容增长，最多保留最近 24 KB；右击回显区有「滚动到底」，不在转换状态时还有「重置回显」。

> **注意：** 字幕通过 `subtitles` 滤镜烧进画面，只支持 SRT / ASS 等文本字幕；PGS 这类图形字幕会被标记为失败。滤镜的 `si` 参数按字幕流序号计数 (0 起)，不是文件的绝对流索引。

> **注意：** 转换需要 ffmpeg 构建带 `libx264` / `libx265` / `libsvtav1` 编码器；缺失时该预设会在回显里报 `Unknown encoder`。

> **注意：** 同一批里两个源文件同名 (例如 `A/01.mkv` 与 `B/01.mp4`) 且输出到同一目录时，后一个会用 `<源目录名>_<文件名>_结果.mp4` 区分；源目录名也相同则追加序号，不会互相覆盖。

### 设置界面

- 左侧导航顶部是 `text_base()` 的「设置导航」标题，底色浅色取主题灰、深色固定 `#191919`；导航项 32px 高、12px 横向内边距，未选中是 `muted_foreground` 文字，悬停、按下与选中都只换成 `accent_foreground` 文字、不铺任何底色；点导航项会把右栏滚到对应一节；
- **外部工具**：FFmpeg / FFprobe / MediaInfo / Whisper-Server / yt-dlp / Node.js 六个路径，顺序即解析优先级的一半。优先从环境变量读取，其次按 PATH 搜索，再次用配置目录 `bin` 下由程序托管的那一份；都没有时 FFmpeg 与 yt-dlp 会在第一次下载任务里由 `yt-dlp` crate 在后台自动下载。「浏览」手动选择可执行文件，「自动」重新检测；手动指定的路径写入配置文件，字段为 `null` 表示重新跟随自动检测；Node.js 与其它工具一样可以「浏览」指定，解析到的路径在取元数据时以 `--no-js-runtimes --js-runtimes=node:<路径>` 交给 yt-dlp (先清空 yt-dlp 默认启用的 deno，否则装了 deno 的机器会一直选 deno)，输入框空白时提示「未检测到 Node.js，YouTube 的部分格式将取不到」；
- **Whisper 参数**：模型 (`tiny` / `base` / `small` / `medium` / `large-v3` / `distil-large-v3`)、语言 (`auto` / `zh` / `en` / `ja`)、设备 (`auto` / `cpu` / `cuda`)，三个下拉菜单三等分一行。服务由程序按需拉起：参数变化或服务没响应时重启，端口上已有别人启动的 Whisper 服务则直接复用；本程序启动的服务在窗口关闭时一并结束，关窗或进程崩溃时由 Job Object 兜底杀掉子进程；
- **AI 模型**：API 地址、API Key (默认打码，点眼睛显示)、模型名与提示词。总结请求只发各服务商都认的 `model` / `messages` / `temperature` / `stream`，超时 180 秒，429 与 5xx 自动重试；
> **注意：** API Key 以明文保存在配置目录的 `config.json` 里；日志、状态栏与任务名只保留 URL 的协议、主机与路径，不写查询参数、cookies 值与 Key。需要更强保护时请自行加密该文件或使用系统盘加密。
- **保存**：最上面是只读的配置保存目录 (由 `--config-dir` 或默认位置决定)，右侧「打开」直接在资源管理器里打开它；下面分别是可改的下载保存目录与转换保存目录，留空则用默认的 `%USERPROFILE%\Downloads\video-toolbox` (两者默认值相同)。转换保存目录决定转换界面在不勾选「输出到源目录」时的默认输出位置。

路径输入框与提示词输入框都直接用 `gpui-kit-skeuomorph` 的 `DoubleBorderInput` 组件，输入状态由组件持有；提示词是多行输入，高度随内容在 3 ~ 8 行之间自动增长。

#### 配置文件目录

默认 `%APPDATA%\video-toolbox\`：

| 文件 | 说明 |
| --- | --- |
| `config.json` | 外部工具路径、下载目录、Whisper 参数与 AI 模型设置 |
| `downloads.json` | 下载记录 (标题、时间与四个文件的路径) |
| `bin\` | 自动下载的 `yt-dlp.exe` 与 `ffmpeg.exe` |
| `logs\video-toolbox.log` | 运行日志：启动环境、每个工具解析到的路径、任务的阶段与失败原因，以及每条媒体流的格式号与 CDN 主机；超过 2 MB 轮转成 `video-toolbox.1.log` |

启动参数 `--config-dir <目录>` 可以把这一次运行的配置换到别处，调试与截图核对时用它避免污染真实配置；当前生效的配置目录会只读显示在「设置 → 保存」的第一行，点「打开」即可打开它：

```bash
cargo run -- --config-dir D:\temp\video-toolbox
```

### 环境变量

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

### 界面核对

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
cargo test -- --ignored --test-threads=1 a_real_download
```

`VIDEO_TOOLBOX_TEST_ACTION` 可取 `audio` (默认) / `video` / `summary`；`summary` 会真的拉起 Whisper-Server 转写，但没有 API Key 时会在总结这一步停下，正好用来核对转写产物。

转换链路有一条真实文件的端到端测试，默认忽略；指向一个带内封文本字幕的视频即可跑通探测、参数构造与字幕烧录：

```bash
VIDEO_TOOLBOX_TEST_MEDIA="D:/videos/sample.mkv" cargo test -- --ignored --test-threads=1 convert_a_real_video
```

### 端到端测试 (默认忽略)

仓库里共有 5 条真环境用例，全部带 `#[ignore]`，默认的 `cargo test` 不会执行。它们会写固定的临时目录，还共用日志单例，**建议加 `--test-threads=1` 逐条跑**，避免并行时互相抢目录与日志。

| 用例 (过滤词) | 环境变量 | 产物核对点 |
| --- | --- | --- |
| `analyze_a_real_media_file` | `VIDEO_TOOLBOX_TEST_MEDIA` | 只读素材；加 `--nocapture` 打印归一化后的 `MediaEntry` |
| `convert_a_real_video_with_the_last_subtitle` | `VIDEO_TOOLBOX_TEST_MEDIA` (素材需带内封文本字幕) | `%TEMP%\video-toolbox-convert-test\` 下的 `..._结果.mp4` 非空；回显含 `-vf` 与 `完成：` |
| `a_real_download_produces_a_record` | `VIDEO_TOOLBOX_TEST_URL`，可选 `VIDEO_TOOLBOX_TEST_COOKIES` 与 `VIDEO_TOOLBOX_TEST_ACTION` | `%TEMP%\video-toolbox-e2e\downloads\<标题>\` 下的视频 / 音频；日志在 `%TEMP%\video-toolbox-e2e\logs\video-toolbox.log` |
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
cargo test -- --ignored --test-threads=1 a_real_download

# 补下视频 / 音频：换同一个 URL 再跑两条
VIDEO_TOOLBOX_TEST_URL="https://www.youtube.com/watch?v=R4004JF6Nlw" cargo test -- --ignored --test-threads=1 a_real_redownload_writes_the_audio_back
VIDEO_TOOLBOX_TEST_URL="https://www.youtube.com/watch?v=R4004JF6Nlw" cargo test -- --ignored --test-threads=1 a_real_redownload_writes_the_video_back
```

> **注意：** 下载类用例会真的联网并调用 yt-dlp / ffmpeg；首次运行时可能先把 yt-dlp 与 ffmpeg 下载到配置目录的 `bin\` 下。转换用例要求素材里至少有一条 SRT / ASS 文本字幕，否则会直接断言「测试素材没有内封软字幕」。

## 常见问题

- **首次下载前要等一会儿**：`yt-dlp.exe` 与缺失的 `ffmpeg.exe` 会从 GitHub 自动下载到配置目录的 `bin\`，状态栏会显示「首次使用，正在下载 yt-dlp…」。
- **B 站下载 403**：B 站的媒体流由程序自带的下载器带上 `Referer: https://www.bilibili.com/` 直取；`yt-dlp` 给出的请求头里本来有 Referer，但 `yt-dlp` crate 的 `HttpHeaders` 没有这个字段，会把它丢掉，旧版本就是这样在源站上稳定 403 的。现在仍然 403 时多半是该清晰度需要登录态，填上 `cookies.txt` 再试。
- **YouTube 提示需要登录**：在浏览器里导出 Netscape 格式的 `cookies.txt`，填到「cookies.txt 路径」。
- **抖音提示 `Fresh cookies ... are needed`**：这是 yt-dlp 抖音提取器在 web 详情接口返回 403 时的固定报错，并不一定代表 cookies 过期；程序会自动改用移动分享页兜底。若兜底也失败，确认 `cookies.txt` 里含有 `iesdouyin.com` 或 `douyin.com` 的 `ttwid`，再重新导出一次。
- **YouTube 只给 360p**：YouTube 的 SABR 实验下，部分视频只提供音视频合流的低清格式 (实测 `DgsOLovpJ-w` 只剩 360p 的 18)，程序会退回保存这份合流文件，画质没有更高可选。
- **想升级 yt-dlp / 提取器失效**：程序不会自动升级 yt-dlp。托管副本在 `%APPDATA%\video-toolbox\bin\yt-dlp.exe`，执行 `yt-dlp.exe -U` 即可原地更新；设置里手动指定的副本请用对应包管理器或官方发布页更新。日志在每次任务开始时会记 `yt-dlp 版本：... · 路径 ...`，先对比版本再判断是不是提取器本身的故障。
- **转写结果是空的**：Whisper-Server 默认开启 VAD，纯音乐或没有人声的音频会被过滤成空文本，此时不会生成总结。
- **Whisper 启动失败 (退出码 1)**：多半是端口被占用，或选的模型本地没有缓存又处于离线环境；换端口或先用 `Whisper-Server.exe --model <名称>` 单独启动一次让它下载权重。
- **下载很慢或中途失败**：部分 CDN 会中途断开连接，程序会把同一路流重试两次；仍然失败时状态栏会给出具体原因。
- **任务卡在「正在解析」或「正在分析」**：ffprobe / mediainfo 单文件 120 秒、yt-dlp 取元数据 600 秒、ffmpeg 抽音频 600 秒、Whisper 启动 300 秒、转写 900 秒都会超时退出；先看日志里的最后一条阶段与报错。
- **转换报 `Unknown encoder 'libsvtav1'`**：当前 FFmpeg 构建没带 SVT-AV1 编码器；换 H.264 / H.265 预设，或换一个带 `libx264` / `libx265` / `libsvtav1` 的 FFmpeg 构建。
- **选了字幕却没有烧进画面**：只有 SRT / ASS 这类文本字幕能烧录，PGS 等图形字幕会在该行标记失败并写进命令回显；另外确认选中的是想要的字幕轨。
- **转换输出被跳过**：目标 MP4 已存在时该行标记「已存在，跳过」；删掉旧输出或换一个输出目录再试。
- **想查某次失败的原因**：配置目录下的 `logs\video-toolbox.log` 记了启动时的工具解析结果、任务的每个阶段、每条流的格式号与 CDN 主机和完整报错，先翻最后几十行。状态栏右侧的「打开日志」直接打开这份文件，「复制状态」把完整状态文案放进剪贴板 (状态栏显示会截断，复制不会)。
- **许可证**：本项目以 GPL-3.0-only 分发，详见下方「许可证」一节。

## 许可证

本项目以 **GPL-3.0-only** 分发，全文见根目录的 [LICENSE](LICENSE)。`yt-dlp` crate 同样是 GPL-3.0-only；分发编译好的 `video-toolbox.exe` 时请一并遵守 GPL 的源码提供要求。

## 更新说明

### v1.5.3

- 统一信息 / 下载 / 转换 / 设置四页的内容块垂直间距：新增 `BLOCK_GAP_FIRST` (12) 与 `BLOCK_GAP` (6) 两个口径，每节的第一块内容取前者、同组的后续块取后者，与 `section` 自身的 6px 间距叠加后是 18px 与 12px；
- 原先 4 / 6 / 8 / 10 / 12 混用的间距全部按这两个常量重排：每节的第一块不再贴得比标题还近 (信息页的「选择文件」由 4px 变为 12px)，按钮行与进度条、表格与预览等强关联元素之间的留白也统一成 6。

### v1.5.2

- 下载管理表格的右键菜单新增「打开链接」，用系统默认浏览器打开这条记录当初下载的视频地址，排在「打开目录」上面；链接原样交给浏览器，抖音短链也由浏览器自行跳转；
- 空链接由平台层直接忽略，不会弹出一个空的浏览器窗口。

### v1.5.1

- 同步 `gpui-kit-skeuomorph` 到 0.2.1 (`c005715`)：浅色模式下输入框的填充由 `#ffffff` 改为 `#fdfdfd`。纯白在浅色卡片上比周边更亮，压一格后层次更柔；四道边框与文字色不变，轮廓没有变化；
- 单行与多行输入共用同一套外壳，路径输入框、提示词、AI 模型参数等全部输入框一并生效，深色与禁用态不受影响。

### v1.5

- 迁移到 `gpui-kit-skeuomorph` 0.2.0 (`55c9fb7`)：库移除了 `gradient_select` 自由函数与共享状态实体，下载 / 转换 / 设置页的下拉菜单改为逐实例 `GradientSelect`；
- 下拉菜单宽度按当前窗口与侧栏折叠状态同步，禁用态与预设切换直接在原控件上更新；库新增 `set_width` / `set_options` / `set_disabled` 三个 setter；
- 用户可见行为不变，本次为依赖迁移。

### v1.4

- 抖音链接解析失败时自动改用移动分享页兜底：yt-dlp 的抖音提取器会被 web 详情接口的 403 挡住，即使 cookies 完整也会报 `Fresh cookies ... are needed`；现在从 `_ROUTER_DATA` 取标题、作者、时长与视频地址，拼成音视频合流格式后复用下载、抽音频、转写与总结链路，`playwm` 地址换成无水印的 `play`，源分辨率高于 1080p 时请求 1080p；
- 同步 `gpui-kit-skeuomorph` 到 0.1.6 (`54691982`)；
- 文字按钮不再挂 tooltip，仅保留图标按钮的悬停提示。

### v1.3.2

- 修复 B 站视频下载偶发 `Unexpected HTTP status 403`：媒体流改由程序自带的下载器带上 `Referer: https://www.bilibili.com/` 直取，不再指望「碰巧分到不校验防盗链的边缘节点」；m3u8 / mpd 清单与其它站点仍走 `yt-dlp` crate；
- 下载日志补充每条流的格式号、CDN 主机与实际使用的下载器，403 时额外提示是防盗链还是会员登录态的问题。

### v1.3.1

- 下载页的「视频链接」支持一键清空：有内容时输入框右侧出现一个小叉，点一下清空并保持焦点，空态与其它输入框一致。

### v1.3

- 设置页的「Deno 路径」改为「Node.js 路径」：Deno 团队并入 Cloudflare、运行时停止开发，yt-dlp 的 JS 运行时改用 Node.js (≥22)；配置字段从 `deno` 改为 `node`，环境变量为 `NODE` / `NODE_HOME`，取元数据时以 `--no-js-runtimes --js-runtimes=node:<路径>` 交给 yt-dlp (先清空 yt-dlp 默认启用的 deno，否则装了 deno 的机器会一直选 deno)；
- 兼容 YouTube 只剩音视频合流格式的情况：YouTube 的 SABR 实验下，部分视频只返回一个合流格式 (实测只剩 360p 的 `18`)，单独的视频流与音频流都取不到；现在视频任务直接保存合流文件，音频任务用 ffmpeg 从合流文件抽出 `audio.m4a`，补下视频 / 补下音频同样处理；
- 重新下载视频 / 音频时把记录里的 cookies 也交给下载器，与首次下载保持一致；
- 端到端测试新增 `VIDEO_TOOLBOX_TEST_COOKIES`，并补上「重新下载视频」用例。

### v1.2

- 顶栏页面导航组右侧加了左侧导航栏折叠开关：`panel-left-dashed` / `panel-left` 两枚渐变描边图标按钮原位互换，收起或恢复「下载 / 转换 / 设置」三页的左侧导航栏，右栏等分控件宽度随之重排；信息页没有左侧导航，开关在那里禁用；
- 顶栏的两枚开关合并成通用的 `IconToggle` 组件 (同一套渐变描边、按下态与禁用态)，置顶开关也改用它。

### v1.1

- 窗口标题在程序名后加了版本号 (形如「视频工具箱 v1.1」)，写法与 README 的版本号一致，末位 0 省略；版本号取自 `Cargo.toml`，由 `env!("CARGO_PKG_VERSION")` 在编译期注入，代码里没有第二份版本常量。

### v1

第一个正式版本。

- 顶栏渐变描边按钮组切换「信息 / 下载 / 转换 / 设置」，右侧按钮组指示并切换浅色 / 深色；
- 顶栏「浅色 | 深色」左侧的置顶开关：`pin` / `pin-off` 两枚渐变描边图标按钮原位互换，按下后窗口置顶并回报状态栏；
- 顶栏下边、状态栏上边各有一条 1px 分隔线；
- 信息界面：直接在表格上拖放分析、列排序与列宽调整、条目右键菜单 (复制信息标签 / 删除条目，无图标，删除项用语义色)，以及表格下方的「全部复制」「清空列表」「撤销操作」；
- 下载界面：左侧「下载导航」与设置页同款，视频链接、cookies.txt 路径 (输入框 + 「浏览」) 与「执行操作」下拉菜单三等分一行，默认「下载音频并总结」；「开始」「重置」在左、「终止」在右，任务进行中「开始」禁用、「终止」可用，空闲时反过来；进度条只在任务运行期间出现，完成或终止后消失；随内容长高的总结预览 Markdown 区与固定高度的下载管理表格；总结预览先丢掉 Markdown 第一行，正文 `text_sm`、二级标题 `text_base`、三级及之后 `text_sm`；右击记录可打开目录、预览总结、重新转写、重新总结或删除记录；
- 下载链路：`yt-dlp` crate 取元数据与抓流、ffmpeg 合流、Whisper-Server 转写、OpenAI 兼容接口总结，四类文件按视频标题分目录保存，记录写入 `downloads.json`；
- 设置界面：左侧带「设置导航」标题的灰色导航 (深色 `#191919`) 与「外部工具 / Whisper 参数 / AI 模型 / 保存」四节，导航项可点击并滚动到对应一节；FFmpeg / FFprobe / MediaInfo / Whisper-Server / yt-dlp / Deno 六个路径用 `DoubleBorderInput`，「浏览」「自动」无图标并靠右对齐 (Deno 路径经 `--js-runtimes` 传给 yt-dlp，缺失时提示 YouTube 功能不完整)；Whisper 三个下拉菜单三等分一行，与 AI 四个输入框、下载保存目录、转换保存目录一样即时写回配置；「保存」一节最上面是只读的配置保存目录与「打开」按钮；
- 启动跟随系统深浅色与主题色，顶栏与状态栏挂 Windows 11 Mica 材质；
- 状态栏左侧显示操作提示、右侧只显示「共 N 条」，浅色模式文字固定 `#333333`；
- 运行日志写到配置目录的 `logs\video-toolbox.log` (启动环境、工具解析结果、任务阶段与失败原因，2 MB 轮转)；
- 下载管理右击可「重新下载视频」「重新下载音频」，总结预览与下载表格的空态换成居中的大号图标；
- 数据表格的删除项前面加分隔线；下载管理的「打开文件夹」更名「打开目录」，信息页右击也新增「打开目录」；总结预览有内容时可右击「重置预览」，回到空态；
- 表格选中底色与右击聚焦边框跟随系统主题色；设置导航当前项用中性色，不染主题色、也不铺背景；
- 程序图标取自仓库根目录的 `icon.ico`，编进 exe 资源段，标题栏与任务栏一起生效；
- `utils/` 三脚本 (build / drop / install) 一键打包为 `Setup.ps1` + `Setup.cmd` 安装器，桌面快捷方式名为「视频工具箱」；
- 调试与发布构建都不带控制台，调用外部命令不闪黑窗口；
- 转换界面：左侧「转换导航」与四节主体；拖入视频即探测时长与内封软字幕，表格六列 (文件名 / 字幕 / 状态 / 进度 / 速度 / 剩余时间)，字幕下拉菜单默认第一条、有字幕时最后一项为「关闭」、无字幕时禁用并显示「无字幕」，空表只显示占位图标；预设参考 Batch-Encode 的 SVT-AV1 / H.264 / H.265 三档，切换预设重置 CRF、速度与像素格式；「输出到源目录」勾选后输入框与「浏览」禁用，取消勾选恢复原路径；左侧「开始」「暂停」、右侧「中止」，转换中「开始」与预设控件禁用、「暂停」「中止」可用，点下暂停后按钮立即禁用，空闲时反过来；暂停会完成当前文件后停下，剩余文件等待继续；转换中禁止拖入新视频、字幕下拉菜单与源目录相关控件一并禁用；逐文件显示进度、速度与剩余时间，进度列改用 `ThemeProgress` (小进度按圆点绘制)，命令回显实时追加且高度随内容增长，右击有「滚动到底」与空闲时的「重置回显」，转换中「移除条目」禁用；
- 转换链路：ffmpeg 烧录内封文本字幕 (按字幕流序号传 `si`)、AAC 重编码或复制原音轨、`+faststart`；输出文件在源文件名后加 `_结果`，已存在的目标跳过；失败原因留在命令回显与日志里。
