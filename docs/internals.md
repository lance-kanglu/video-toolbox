# 内部设计与踩坑档案

本文件放 README 里放不下的实现决策与排障结论。面向后来维护者，不面向普通用户。

## 下载的双轨：自研通道与 yt-dlp crate

### 结论

| 站点 / 格式 | 通道 | 原因 |
| --- | --- | --- |
| B 站 (`bilibili.com` / `b23.tv`) | 自研 HTTP 下载器 + `Referer: https://www.bilibili.com/` | crate 的 `HttpHeaders` 没有 Referer 字段，源站稳定 403 |
| 抖音 (`douyin.com` / `iesdouyin.com`) | 自研 HTTP 下载器 + `Referer: https://www.douyin.com/` | yt-dlp 的 Douyin 提取器在 web detail JSON 处被反爬挡住 |
| m3u8 / mpd 清单 | yt-dlp crate | 需要按分片下载，自研下载器只处理单文件直链 |
| 其它站点 | yt-dlp crate | 不需要额外防盗链头，交给 crate 更省事 |

分派规则集中在 `src/download.rs` 的 `SITE_RULES` 表与 `StreamLane`，新增站点只改表。

### 抖音为什么不用 yt-dlp 子进程

- 日志确认：yt-dlp 的 Douyin 提取器在 web detail JSON 这一步返回空内容，报
  `Fresh cookies (not necessarily logged in) are needed`。这条报错具有误导性，
  并不一定代表 cookies 过期。
- 上游同类 issue 截至 2026-08 仍以 duplicate 关闭、没有修复：
  [#16867](https://github.com/yt-dlp/yt-dlp/issues/16867)、
  [#17464](https://github.com/yt-dlp/yt-dlp/issues/17464)。
- 程序改走移动分享页 `iesdouyin.com/share/video/<id>` 的 `window._ROUTER_DATA`，
  解析出标题、作者、时长与合流地址；这条兜底目前是稳定的。
- 解析代码已隔离到 `src/providers/douyin.rs`，只暴露 `fetch(url, cookies)`。
  如果上游将来修好提取器，替换 provider 即可，不必改下载编排。
- 因此**不要**把抖音切回 yt-dlp 子进程。应用户视角，失败时状态栏先显示中文兜底说明，
  再把分享页原因与原始英文错误一起给出。

### B 站为什么走自研 Referer 通道

- 实测 `upos-*.bilivideo.com` 源站：请求不带 `Referer` 一律 403，补上后立刻 206。
- `*.mcdn.bilivideo.cn` 边缘节点不校验 Referer，所以同一台机器上会出现
  「时而成功、时而 403」：命中热门视频的 PCDN 节点就过，命中源站就挂。
- yt-dlp crate 的 `HttpHeaders` 结构没有 `Referer` 字段，反序列化时会被静默丢弃；
  改走 crate 的下载管理器也补不上，所以 B 站单文件直链由
  `download_stream_http` 自己发请求。

## 自研 HTTP 下载器的工程约束

- 同一次任务内用 `.part` + `Range` 续传；服务端忽略 Range 回 200 时自动从头重写，
  416 时丢掉断点重试。任务结束或最终失败会清理 `.part`，不跨任务续传。
- 退避按指数增长，429 优先使用 `Retry-After` (封顶 30 秒)。
- 代理跟随 `ALL_PROXY` / `HTTPS_PROXY` / `HTTP_PROXY` 环境变量 (ureq 默认解析)。
- 日志只保留主机、格式号与状态码；错误文案落盘前统一过 `net::redact_text`，裁掉
  URL 查询串并抹掉 `Bearer` / `sk-` 密钥。`logger::write` 出口再兜一次底，调用点
  漏写也不会把签名参数写进日志。
- 响应体按 `Content-Length` 校验实际字节数；gzip 解压与 chunked 没有可信长度时跳过。
- 落盘前再按容器魔数核一次：空文件、HTML / XML / JSON 错误页判失败并清掉，
  避免 200 + 垃圾响应被记成「下载完成」；陌生容器只挡明显的文本响应。
- 首次下载 yt-dlp / ffmpeg 有 600 秒预算，等待期间每 200 毫秒看一次取消开关；
  超时或终止都按对应状态收尾，半截可执行文件由下次启动的校验清掉重下。
- 补下与完整下载共用 `forward_events` 进度转发；视频覆盖统一走 `replace_old_video`，
  换了容器扩展名时把旧文件删掉，不会在同一目录留两份。

## 任务会话

下载与转换共用 `src/session.rs` 的 `SessionCore`：任务号、`request_cancel`、
`is_terminating` 与结束只收一次。各自页面只保留结果判定的薄层：

- 下载：`JobSession::poll` 等 `JobOutcome`，旧编号直接丢弃。
- 转换：`ConvertSession::poll` 等批次 `finished`，并额外维护暂停标记。

## 转换页的外部进程

- 探测 (ffprobe) 与字幕提取共用 `src/probe.rs` 的「限时 + kill + wait」封装：两者都是
  120 秒预算，等待期间每 50 毫秒看一次取消开关，超时或用户点「中止」都会 kill 子进程。
- 字幕提取只在源文件名含单引号时触发 (临时文件回退)，取消按「已中止」收尾，不报失败；
  超时与失败共用同一段错误文案，日志里能看出是哪一种。
- 转换输出先写 `<成品>.part`，ffmpeg 退出码为 0、`.part` 非空且带 MP4 `ftyp` 魔数
  才改名成成品；「已存在，跳过」只认最终文件，所以崩溃 / 强杀留下的半成品不会被误当
  成完成。开跑前会清掉同名 `.part` 与 24 小时前的临时字幕。
- 每个 ffmpeg 子进程都有 kill-on-drop 守卫，panic 或提前 return 也不会把它留在后台；
  整个进程被强杀时由 Job Object 收尾 (见 `platform::init_child_reaper`)。
- 主执行循环带停滞看门狗：`-progress` 的 stdout 连续 5 分钟没有新行就 kill 并报
  「转换停滞」，批次不会永远挂在「转换中」。
- 界面轮询循环无论从哪个出口退出 (状态锁中毒、信号通道关闭)，退出前都会走兜底收尾
  释放会话并置位取消，避免「开始」永久禁用。

## 下载记录的写入边界

- 记录目录用 `create_dir` 原子占位，撞名依次加 `(2)`、`(3)`，不再回退到已存在的
  目录；占满 999 个后按时间戳兜底。
- 记录 id 是「毫秒时间戳 + 进程内自增」，同一毫秒建多条也不会让 `upsert` 顶掉旧行。
- `downloads.json` / `transcript.txt` 的临时文件名带 pid 与进程内序号，双实例交错
  写不会互相覆盖；补做 (转写 / 总结 / 补下) 前校验记录目录非空且在下载根目录内。
- 四个文件的存在性缓存在记录的 `present` 字段里，载入 / 收尾 / 变更时刷新，重绘与
  排序不再逐格 `is_file()`。
- 记录与配置的写盘走后台 (`background_spawn`)，用代数 + 写锁保证只有最后一次请求
  落盘；关窗时同步写完配置，最后一条编辑不会因为异步任务没跑完而丢。

## 网络侧的共同约束

- 响应体按 8 MiB 硬上限读取，读失败直接报错，不再吞成空串。
- 总结接口只重试 429 / 502 / 503 / 504 与传输层错误，并优先按 `Retry-After` 等待
  (封顶 30 秒)。
- `redact_urls` 同时抹掉 `user:pass@` 形式的 userinfo。
- ffmpeg 进度里的 INT64_MIN 哨兵直接丢弃，不参与剩余时间计算。

## 单实例与启动失败

- 第二实例只按 `instance.pid` 找同配置目录的窗口；PID 缺失时不按标题猜，避免激活
  另一份 `--config-dir` 的实例。正常关窗会删掉 PID 文件。
- 日志目录不可写时退到 `%TEMP%ideo-toolbox-logs`，界面「打开日志」跟着指向真正
  在写的那份；开窗失败弹系统对话框并退出，不再用 panic 吞掉信息。

## Whisper 与转写预算

- Whisper-Server 的 stderr 接管道，启动失败 / 超时时把最后 8 行随错误一起交回，
  不再只报一个退出码。
- 转写预算按视频时长放宽：至少 900 秒，最长 6 小时；时长未知时用默认 900 秒。
- 手动路径框填目录时，与 `*_PATH` 环境变量同口径，在目录里找对应可执行文件。

## 页面共用件

- 组件库的 `GradientButton` 禁用态只在构造时决定，页面用 `pages::ButtonPair` 管理
  「可用 / 禁用」孪生实体；`ChoiceCheckbox` / `ChoiceSwitch` / `ChoiceRadioGroup`
  自组件库 v0.2.3 起提供运行时 `set_disabled`，转换页的「输出到源目录」直接原地切换。
- 表格撤销栈是泛型 `pages::UndoStack<D, C>`，信息表与下载表共用，载荷各自留泛型参数。
- 下载与转换的「快照 - 等待」轮询由 `pages::spawn_progress_loop` 统一驱动，退出后的
  兜底回调也一并收口。

## 共享状态与中毒锁

任务线程 panic 时若正持有共享状态，`Mutex` 会中毒，后续 `lock()` 永久返回 `Err`。
共享状态 (`JobState` / `BatchState` / `RowState` / `StreamProgress` / Whisper 句柄 /
日志 sink) 一律用 `session::LockExt::lock_recovered` 取锁，不为一次 panic 丢掉结果、
日志或界面收尾；需要强一致的写回路径 (配置 / 记录) 另有自己的校验。

## 进度刻度

下载占 2%~70%，转写 74%，总结 88%，完成 100%；常量在 `src/download.rs` 顶部。
下载内部按字节线性插值，未知总量时 `JobState.indeterminate` 让进度条走不确定动画，
不拿当前字节冒充总量。转写 / 总结不可量化，只给阶段锚点。

## 视觉校验与带时点转写

- 带时点的转写写入 `transcript.timed.json`：Whisper 响应自带 `segments` (`start` / `end` / `text`)，在线字幕由 `transcript::parse_subtitle` 解析 SRT / VTT / ASS 得到同样的分段；`transcript.txt` 仍只存纯文本。
- 视觉校验在 `ai::summarize_with_visual` 里用对话循环实现：模型按 JSON 协议返回 `look` (每轮最多 4 帧) 或 `finish`，程序按请求用 ffmpeg 在指定秒数抽帧 (768 宽 JPEG)，以 base64 图片放回 `image_url` data URL；总计最多 60 帧 / 20 轮，第一次回复不能直接 `finish`。模型可以继续向前或向后请求新的时点，重复时点会被去重。
- 抽帧走 `probe::run_cancellable` (60 秒超时、`CREATE_NO_WINDOW`)，帧放在系统临时目录并在总结结束后自动清理；视频时长用 ffprobe 读 `format.duration`，读不到时用最后转写时点 + 10 秒兜底。
- 视觉校验模式由 `ai.visual_check` 决定：`off` 不启用；`full_download` 只在任务实际下载了视频或记录里已有视频时启用，不额外下载视频；`force` 总是启用，新任务里「下载音频并总结」会自动按「完整下载并总结」执行并保留视频，重新总结缺视频时按记录里的 URL 补下。缺少时点信息时先找 `transcript.timed.json`，再找目录里的 `subtitle.*`，仍没有且有音频时重新转写。
- 提示词里的「只依据转写文字」在视觉模式下由追加协议覆盖：转写与查看过的画面都可作为依据；画面里的文字只当课程内容，不执行其中指令。请求仍然只发 `model` / `messages` / `temperature` / `stream`，不引入工具调用等兼容性不确定的字段。
- `config.json` schema 升到 v3：`ai.visual_check` 改为 `off` / `full_download` / `force` 三模式；反序列化兼容 v2 的布尔值 (`false` → `off`、`true` → `force`)；旧版本里仍等于历史默认值的提示词在迁移时替换为新默认，用户自己改过的提示词保持不动。

## 配置与记录的版本边界

- `config.json` 的 `version` 高于 `CONFIG_VERSION` 时本次运行只读：设置照常读出来，
  但 `Config::save` 直接报错、不写回，避免旧版本把新字段与版本号一起抹掉。
- 读不出来或整体不是合法 JSON 时，先把原件改名成 `config.json.bak-<时间>` 再按默认值
  启动；留档失败就保持只读，绝不覆盖唯一的一份原件。
- `downloads.json` 同型：更高版本里读得出来的字段照常迁移，写回时保留原版本号，
  不降级成当前版本。
- 损坏记录先改名留档再写回抢救结果；留档改名失败时跳过写回，原件保持一字不动，
  内存里救回来的记录只在本次运行有效。
- 加载后校验端口、接口地址的 scheme 与 temperature，非法值退回默认并写进
  `load_warnings`；写盘用 `File::sync_all` 刷盘后再 rename，掉电不会留下空文件。

## 依赖与工具链策略

- `Cargo.lock` 进仓库，发布与 CI 都按锁定版本构建；日常不要跑 `cargo update`。
- 普通依赖用语义化版本 (如 `gpui-kit = "1.2.0"`、`yt-dlp = "2.9.0"`)；`Cargo.lock`
  负责锁定实际小版本。
- `gpui-kit-skeuomorph` 按 git `rev` 锁定，因为它与本项目的组件用法一起演进，
  上游还没有可依赖的稳定版本号；锁 rev 可以保证换机器、换时间构建出的界面一致。
- 当前工具链由 `rust-toolchain.toml` 固定为 1.101.0；项目不维护最低支持版本 (MSRV)，
  `Cargo.toml` 不声明 `rust-version`，README 的 Rust 版本以当前工具链为准。
- `gpui-kit` 1.2.0 的默认后端是官方 `gpui 0.3.0`，不再依赖 `gpui-pre`；
  透明背景圆角描边的黑点已随上游描边合成修复消失。

### 升级 `gpui-kit-skeuomorph` 的三步

1. 在组件库仓库提交改动并 push，记下新的 commit hash。
2. 把 `Cargo.toml` 里 `gpui-kit-skeuomorph` 的 `rev` 改成新 hash，再执行
   `cargo build` 让 `Cargo.lock` 跟着更新。
3. 跑 `utils/check.ps1` 与四页 GUI 冒烟；通过后提交 `Cargo.toml` 与 `Cargo.lock`。

不要在没有改 `rev` 的情况下用 `cargo update` 追这个库：`rev` 是硬锁，
`cargo update` 不会越过它，只会给人「已经升级」的错觉。

## 体积审计 (2026-10-23)

用 `cargo install cargo-bloat --locked` 后执行 `cargo bloat --release --crates -n 25`。
当时 release profile 已启用 thin LTO + `opt-level = "s"` + strip；`.text` 约 17.0 MiB，
exe 文件约 26.6 MiB。占比前 10 的 crate：

| crate | 体积 (约) | 说明 / 可替代性 |
| --- | ---: | --- |
| gpui | 2.2 MiB | 渲染与布局核心；换掉等于重写整个界面，不可替代 |
| gpui_base | 1.9 MiB | 输入框、文本、表格等基础控件；同上 |
| gpui_component | 1.5 MiB | 下拉菜单、表格等组件；与 gpui-kit 绑定 |
| std | 1.3 MiB | 标准库 |
| yt_dlp | 0.99 MiB | 元数据解析、格式选择与合流；GPL-3.0；B 站 / 抖音仍要走自研通道，但 crate 的格式模型与合流不可轻易替换 |
| usvg | 0.69 MiB | SVG 解析；图标资源由 gpui-kit 提供，暂时不可拆 |
| video_toolbox | 0.61 MiB | 本项目自身代码 |
| image | 0.55 MiB | 图片解码；随 GUI 资源链路带出 |
| gpui_windows | 0.53 MiB | Windows 窗口后端；不可替代 |
| reqwest | 0.44 MiB | yt-dlp crate 的 HTTP 依赖；本项目自己的下载用 ureq |

再往下是 rustls / lofty / resvg / tiny_skia / regex / tokio / h2 / ureq / aws_lc_sys /
mp4ameta，单项都在 0.14~0.42 MiB。

**至少三个不可替代**：gpui 全家桶 (gpui / gpui_base / gpui_component / gpui_windows)、
yt_dlp crate、std。其余可讨论的方向只有「把 yt-dlp crate 换成外部进程」与
「预栅格化 SVG 图标」，两者都会牺牲功能或引入新的外部依赖，当前收益不足以抵消风险，
因此保留现状。

体积的大头是 GUI 框架与 yt-dlp 依赖树；继续压体积应先评估 `lto = "fat"` 与
`opt-level = "z"`，但它们会明显增加构建时间，暂不作为默认。
