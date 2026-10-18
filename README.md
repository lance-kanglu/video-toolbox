# video-toolbox

视频工具箱：把视频文件拖进窗口即可读取容器类型、视频流编码、分辨率与色深、音频流编码、采样率与码率；也可以填一个 B 站 / YouTube 链接，走 **yt-dlp 下载 → Whisper 本地转写 → AI 模型总结** 这条链路，并把每次下载的四个文件统一管理起来。

> 当前版本：**v0.1** (版本号以 `Cargo.toml` 为准)

## 部署流程

### 依赖说明

| 程序 | 版本 | 说明 |
| --- | :-: | --- |
| Rust | ≥1.85 | 使用 `edition 2024` |
| gpui-kit | 0.7.3 | 唯一直接 GUI 依赖，带出 gpui / gpui-base / gpui-component / assets |
| gpui-kit-skeuomorph | 0.1.4 | 拟物样式与组件库，`Cargo.toml` 按 rev 锁定远端最新提交 |
| FFmpeg | ≥4.2 | 提供 `ffprobe` 与 `ffmpeg`；下载后的音视频合流也用它 |
| MediaInfo | ≥24.01 | 兜底分析工具；也可在设置界面手动指定 |
| Whisper-Server | ≥1.1 | 本地语音转文字服务；转写与总结时由程序按需拉起 |
| yt-dlp | — | 首次下载时由 `yt-dlp` crate 自动装到配置目录的 `bin` 下，无需手动安装 |
| Deno | ≥2.0 | yt-dlp 解 YouTube 签名用的 JS 运行时；设置里解析到的路径会通过 `--js-runtimes` 交给 yt-dlp |

`FFprobe` / `MediaInfo` / `Whisper-Server` 都可以在设置界面手动指定；`ffmpeg` 与 `yt-dlp` 缺哪个由 `yt-dlp` crate 自己补。`Deno` 没装也不会挡住下载链路，只是 YouTube 的部分格式会取不到。

### 具体步骤

```bash
# 1. 编译 (首次会拉取 Cargo.toml 里锁定的组件库提交)
cargo build
# 2. 运行
cargo run
```

组件库按 `rev` 锁定在 `Cargo.toml`；改库时先提交库，再把这里的 `rev` 更新到新提交。

首次编译要构建 wgpu 全家桶与整套下载依赖，耗时较长且没有输出，不是卡死；之后只改自身代码是秒级。

程序图标取仓库根目录的 `icon.ico`：`build.rs` 用 `winresource` 把它编进 exe 的资源段 (ID 1)，而 GPUI 注册窗口类时正好按 ID 1 取图标，所以 exe、标题栏与任务栏用的是同一张图。这一步需要 Windows SDK 的 `rc.exe` (MSVC 工具链默认带)，缺失时编译会直接报错并提示。

调试构建同样是 Windows 窗口子系统：双击与 `cargo run` 都不带控制台，代价是 `println!` 没有输出。程序内调用 `ffprobe` / `mediainfo` / `ffmpeg` / `Whisper-Server` 时一律带 `CREATE_NO_WINDOW`，不会闪黑窗口。

## 使用说明

### 窗口与主题

- 启动窗口 1024 × 640，最小 600 × 400，启动时水平垂直居中；
- 启动时读取系统浅 / 深色并跟随；顶栏右侧「浅色 | 深色」可手动切换，手动选过之后本次运行不再跟随系统；
- 启动时读取系统主题色并写成 primary 颜色；表格 / 列表的选中底色与右击聚焦边框也从它推导 (底色 20%、边框 30%)；
- 顶栏下边与状态栏上边各有一条 1px 分隔线；状态栏左侧是操作提示，右侧只显示「共 N 条」；浅色模式下状态栏文字固定 `#333333`；
- 顶栏与状态栏透出 Windows 11 的 Mica 系统材质 (build 22621 起)，内容区保持不透明；系统不支持时整窗退回不透明底色。

### 信息界面

1. 把视频文件直接拖到表格区域，仅识别视频文件 (按扩展名判定)；
2. 每个文件在后台调用 `ffprobe`，失败或缺失时回退 `mediainfo`；
3. 表格显示文件名、容器类型、视频流编码、分辨率与色深、音频流编码、采样率与码率，高度跟随窗口剩余空间；点击表头右侧的排序图标可以在降序 / 升序 / 原始顺序之间切换；拖动表头分隔线可以调整列宽，刷新后保持；
4. 在表格条目上右击，菜单依次是「打开目录」「复制信息标签」，一条分隔线之后是「删除条目」。信息标签形如 `1080p HEVC-10bit AAC`，多条音轨用 ` + ` 连接，没有视频轨时是 `N/A N/A AAC`。「打开目录」在资源管理器里定位到这一行的源文件；菜单项不带图标，「删除条目」用主题的语义色 (danger) 标出，并单独用分隔线隔开；
5. 表格下方左侧是「全部复制」与「清空列表」，右侧是「撤销操作」：前者把当前各条信息标签去重后逐行写入剪贴板，清空移除全部结果，撤销可以回退一次删除条目或一次清空。

「采样率与码率」取第一条音轨的采样率与音频码率，例如 `48 kHz · 640 kb/s`。

码率先取 ffprobe 的 `bit_rate`，其次取 Matroska 的 `BPS` 标签，最后用 mediainfo 补缺；容器头里根本没有记录码率时 (例如 ffmpeg 封装的 MKV)，这一栏只显示采样率。

### 下载界面

左侧是与设置页同款的「下载导航」，三节分别是下载视频、总结预览与下载管理，点导航项会把右栏滚到对应一节。

1. 在「视频链接」里粘贴链接；YouTube 需要登录态的视频，在「cookies.txt 路径」里填 Netscape 格式的 cookies 文件 (右侧「浏览」可直接选文件)；
2. 「执行操作」四选一：**仅完整下载 / 仅下载音频 / 下载音频并总结 / 完整下载并总结**，默认停在「下载音频并总结」；
3. 按「开始」后进度条才出现，依次走过下载、合成、转写、总结；「重置」清空两个输入框，并把执行操作恢复默认项；右上角的「终止」会停掉当前任务，进度条随即消失；任务完成或失败后进度条也会自动消失；
4. 下载完成的文件按视频标题分目录存放，一个视频一个文件夹：

   | 文件 | 说明 |
   | --- | --- |
   | `video.mp4` | 合成后的完整视频；仅在选了「完整下载」时存在 |
   | `audio.<ext>` | 纯音频流，保留原容器扩展名 (常见为 `m4a`) |
   | `transcript.txt` | Whisper 转写出的纯文本 |
   | `summary.md` | AI 生成的 Markdown 总结 |

5. 「总结预览」渲染最近一次生成的总结：渲染前会丢掉 Markdown 的第一行 (模型给的一级标题)，正文与列表用 `text_sm`，二级标题用 `text_base`，三级及之后的标题回到 `text_sm`；高度随内容增长，最矮与空态一致；空态是一个居中的文档图标 (与数据表格空态的观感一致，图标取自 `FileText`)；只在有内容时才能右击，菜单里「重置预览」把预览区恢复成空态，磁盘上的 `summary.md` 不动；
6. 「下载管理」表格列出历史记录，`视频 / 音频 / 转写 / 总结` 四列按磁盘上文件是否还在显示「存在」或「缺失」。右击记录的菜单：
   - 「打开目录」在资源管理器里定位到这条记录的目录；
   - 「预览总结」把这条记录的 `summary.md` 渲染到上面的总结预览区；
   - 缺少视频时出现「重新下载视频」，缺少音频时出现「重新下载音频」：沿用记录里的链接与 `cookies.txt`，写回原来的目录，音频视频各自单独补，不重跑转写与总结；
   - 缺少转写时出现「重新转写」，缺少总结时出现「重新总结」(转写也缺就先补转写)；四个补做入口与下载共用同一个进度条与「终止」；
   - 「删除记录」只删记录，磁盘上的文件保留，它与上面的项之间有一条分隔线。

> **注意：** 视频与音频是分别下载后再用 ffmpeg 合流的，所以「仅完整下载」也会临时下载音频流；合成完成后中间文件会被删掉。

> **提示：** 下载管理表格是固定高度，总结预览随内容长高，整页可以上下滚动；下载记录的 `downloads.json` 放在配置目录里，重启后仍然在。

### 设置界面

- 左侧导航顶部是 `text_base()` 的「设置导航」标题，底色浅色取主题灰、深色固定 `#232323`；导航项 32px 高、`px_3` 圆角，选中铺 `accent` 底 + `accent_foreground` 文字 + MEDIUM 字重，未选中是 `muted_foreground`、悬停时同样铺 `accent`；点导航项会把右栏滚到对应一节；
- **外部工具**：FFmpeg / FFprobe / MediaInfo / Whisper-Server / yt-dlp / Deno 六个路径，顺序即解析优先级的一半。优先从环境变量读取，其次按 PATH 搜索，再次用配置目录 `bin` 下由程序托管的那一份；都没有时 FFmpeg 与 yt-dlp 会在第一次下载任务里由 `yt-dlp` crate 在后台自动下载。「浏览」手动选择可执行文件，「自动」重新检测；手动指定的路径写入配置文件，字段为 `null` 表示重新跟随自动检测；Deno 与其它工具一样可以「浏览」指定，解析到的路径在取元数据时以 `--js-runtimes=deno:<路径>` 交给 yt-dlp，输入框空白时提示「未检测到 Deno，下载的 YouTube 功能将不完整」；
- **Whisper 参数**：模型 (`tiny` / `base` / `small` / `medium` / `large-v3` / `distil-large-v3`)、语言 (`auto` / `zh` / `en` / `ja`)、设备 (`auto` / `cpu` / `cuda`)，三个下拉菜单三等分一行。服务由程序按需拉起：参数变化或服务没响应时重启，端口上已有别人启动的 Whisper 服务则直接复用；本程序启动的服务在窗口关闭时一并结束；
- **AI 模型**：API 地址、API Key (默认打码，点眼睛显示)、模型名与提示词。总结请求只发各服务商都认的 `model` / `messages` / `temperature` / `stream`，超时 180 秒，429 与 5xx 自动重试；
- **保存**：最上面是只读的配置保存目录 (由 `--config-dir` 或默认位置决定)，右侧「打开」直接在资源管理器里打开它；下面是可改的下载保存目录，留空则用默认的 `%USERPROFILE%\Downloads\video-toolbox`，输入框的占位文案是「默认目录在用户下载文件夹下」。

路径输入框与提示词输入框都直接用 `gpui-kit-skeuomorph` 的 `DoubleBorderInput` 组件，输入状态由组件持有；提示词是多行输入，高度随内容在 3 ~ 8 行之间自动增长。

#### 配置文件目录

默认 `%APPDATA%\video-toolbox\`：

| 文件 | 说明 |
| --- | --- |
| `config.json` | 外部工具路径、下载目录、Whisper 参数与 AI 模型设置 |
| `downloads.json` | 下载记录 (标题、时间与四个文件的路径) |
| `bin\` | 自动下载的 `yt-dlp.exe` 与 `ffmpeg.exe` |
| `logs\video-toolbox.log` | 运行日志：启动环境、每个工具解析到的路径、任务的阶段与失败原因；超过 2 MB 轮转成 `video-toolbox.1.log` |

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
| `DENO` / `DENO_PATH` | deno 可执行文件本身或它所在的目录 |
| `VIDEO_TOOLBOX_THEME` | `light` / `dark`，强制启动主题，等同手动选过 |
| `VIDEO_TOOLBOX_PAGE` | `info` / `download` / `convert` / `settings`，指定启动页面 |

### 界面核对

`utils/window_capture.py` 是静默抓图脚本 (PrintWindow，不抢前台)，改完界面可以逐页核对：

```bash
python utils/window_capture.py --launch-exe "target/debug/video-toolbox.exe" \
  --env VIDEO_TOOLBOX_THEME=dark --env VIDEO_TOOLBOX_PAGE=settings \
  --arg=--config-dir --arg=D:/temp/video-toolbox --kill --out "target/shots/settings-dark.png"
```

Mica 材质画在窗口背后，`PrintWindow` 抓不到；要核材质得用屏幕 `BitBlt`。

下载链路有一条真联网的端到端测试，默认忽略，要跑就把地址放进 `VIDEO_TOOLBOX_TEST_URL`：

```bash
VIDEO_TOOLBOX_TEST_URL="https://www.bilibili.com/video/BV1GJ411x7h7" \
VIDEO_TOOLBOX_TEST_ACTION=audio \
cargo test -- --ignored a_real_download
```

`VIDEO_TOOLBOX_TEST_ACTION` 可取 `audio` (默认) / `video` / `summary`；`summary` 会真的拉起 Whisper-Server 转写，但没有 API Key 时会在总结这一步停下，正好用来核对转写产物。

## 常见问题

- **首次下载前要等一会儿**：`yt-dlp.exe` 与缺失的 `ffmpeg.exe` 会从 GitHub 自动下载到配置目录的 `bin\`，状态栏会显示「首次使用，正在下载 yt-dlp…」。
- **B 站下载 403**：视频与音频流都带着 yt-dlp 给出的 `Referer` 等请求头去抓；如果仍然 403，多半是链接需要登录态，填上 `cookies.txt` 再试。
- **YouTube 提示需要登录**：在浏览器里导出 Netscape 格式的 `cookies.txt`，填到「cookies.txt 路径」。
- **转写结果是空的**：Whisper-Server 默认开启 VAD，纯音乐或没有人声的音频会被过滤成空文本，此时不会生成总结。
- **Whisper 启动失败 (退出码 1)**：多半是端口被占用，或选的模型本地没有缓存又处于离线环境；换端口或先用 `Whisper-Server.exe --model <名称>` 单独启动一次让它下载权重。
- **下载很慢或中途失败**：部分 CDN 会中途断开连接，程序会把同一路流重试两次；仍然失败时状态栏会给出具体原因。
- **想查某次失败的原因**：配置目录下的 `logs\video-toolbox.log` 记了启动时的工具解析结果、任务的每个阶段与完整报错，先翻最后几十行。
- **许可证**：`yt-dlp` crate 是 GPL-3.0-only，分发本程序的二进制前先确认这一点。

## 更新说明

### v0.1

- 顶栏渐变描边按钮组切换「信息 / 下载 / 转换 / 设置」，右侧按钮组指示并切换浅色 / 深色；
- 顶栏下边、状态栏上边各有一条 1px 分隔线；
- 信息界面：直接在表格上拖放分析、列排序与列宽调整、条目右键菜单 (复制信息标签 / 删除条目，无图标，删除项用语义色)，以及表格下方的「全部复制」「清空列表」「撤销操作」；
- 下载界面：左侧「下载导航」与设置页同款，视频链接、cookies.txt 路径 (输入框 + 「浏览」) 与「执行操作」下拉菜单三等分一行，默认「下载音频并总结」；「开始」「重置」在左、「终止」在右；进度条只在任务运行期间出现，完成或终止后消失；随内容长高的总结预览 Markdown 区与固定高度的下载管理表格；总结预览先丢掉 Markdown 第一行，正文 `text_sm`、二级标题 `text_base`、三级及之后 `text_sm`；右击记录可打开目录、预览总结、重新转写、重新总结或删除记录；
- 下载链路：`yt-dlp` crate 取元数据与抓流、ffmpeg 合流、Whisper-Server 转写、OpenAI 兼容接口总结，四类文件按视频标题分目录保存，记录写入 `downloads.json`；
- 设置界面：左侧带「设置导航」标题的灰色导航 (深色 `#232323`) 与「外部工具 / Whisper 参数 / AI 模型 / 保存」四节，导航项可点击并滚动到对应一节；FFmpeg / FFprobe / MediaInfo / Whisper-Server / yt-dlp / Deno 六个路径用 `DoubleBorderInput`，「浏览」「自动」无图标并靠右对齐 (Deno 路径经 `--js-runtimes` 传给 yt-dlp，缺失时提示 YouTube 功能不完整)；Whisper 三个下拉菜单三等分一行，与 AI 四个输入框、下载保存目录一样即时写回配置；「保存」一节最上面是只读的配置保存目录与「打开」按钮；
- 启动跟随系统深浅色与主题色，顶栏与状态栏挂 Windows 11 Mica 材质；
- 状态栏左侧显示操作提示、右侧只显示「共 N 条」，浅色模式文字固定 `#333333`；
- 运行日志写到配置目录的 `logs\video-toolbox.log` (启动环境、工具解析结果、任务阶段与失败原因，2 MB 轮转)；
- 下载管理右击可「重新下载视频」「重新下载音频」，总结预览与下载表格的空态换成居中的大号图标；
- 数据表格的删除项前面加分隔线；下载管理的「打开文件夹」更名「打开目录」，信息页右击也新增「打开目录」；总结预览有内容时可右击「重置预览」，回到空态；
- 表格选中底色与右击聚焦边框跟随系统主题色；设置导航当前项用中性色，不染主题色、也不铺背景；
- 程序图标取自仓库根目录的 `icon.ico`，编进 exe 资源段，标题栏与任务栏一起生效；
- 调试与发布构建都不带控制台，调用外部命令不闪黑窗口；
- 转换界面暂时留空。
