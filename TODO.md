# TODO

> 2026-10-23 项目评审整理。这里只记待办，不代表已经实现。
> 评审基线：`cargo test` 61 通过 / 5 ignored / 0 失败，`cargo fmt --check` 干净；日志与上游 issue 见 [背景](#背景)。

## 背景

- 日志确认抖音链路：yt-dlp 的 Douyin 提取器在 web detail JSON 这一步返回空内容，报 `Fresh cookies (not necessarily logged in) are needed`；程序改走 `iesdouyin.com/share/video/<id>` 的 `_ROUTER_DATA` 后成功。
- 上游同类 issue 均以 duplicate 关闭，截至 2026-08 仍未修复，见 [#16867](https://github.com/yt-dlp/yt-dlp/issues/16867)、[#17464](https://github.com/yt-dlp/yt-dlp/issues/17464)。
- 因此**不把抖音切到 yt-dlp 子进程**。B 站目前同样走自研抓流，日志里的音频流都是「自带下载器 (附 Referer)」；本清单的方向是保留双轨、硬化自研通道。
- 已确认的决策：分阶段重构；下载保留双轨；新增 `utils/check.ps1` 但**不装 pre-push hook**；TODO 覆盖七类 (架构、下载、测试、构建、数据、文档、UX)。

## 优先级

| 级别 | 含义 |
| --- | --- |
| P0 | 会丢数据、骗用户或留下垃圾，先修 |
| P1 | 决定能不能长期维护，紧随其后 |
| P2 | 体验与工程债，按需推进 |

---

## P0 正确性与数据安全

- [ ] **P0-1 下载流按 Content-Length 校验，提前 EOF 不当成功**
  - 现状：[fetch_stream](src/download.rs#L1195) 读到 0 字节就返回 `Done`，只拿 `content_length` 做进度，不比对实际字节。
  - 做法：结束时 `total > 0 && done != total` 判失败；gzip / chunked 场景跳过长度校验或改用传输层错误；失败删除半截文件。可选 `.part` + `Range`，仅在同一次任务的重试内续传。
  - 验收：本地 HTTP server 发完 `Content-Length` 后提前断开，下载返回错误且目标文件不存在；正常流仍成功。

- [ ] **P0-2 失败路径清理中间文件与空目录**
  - 现状：[download_with](src/download.rs#L646) 在音频下载或合流失败时，已下好的 `video_stream.*` / `muxed.*` 与空文件夹会留下；下次重下还会因为 [unique_folder](src/download.rs#L2136) 生成「标题 (2)」。转写失败时音频本身是产物，应当保留，但中间件同样不该留。
  - 做法：用守卫结构或统一收尾清理本次任务新建、且未写进 `DownloadRecord` 的文件与空目录。
  - 验收：模拟音频下载或合流失败后，目录里只剩可解释的文件，无 `video_stream.*`、无空目录；转写失败时 `audio.*` 仍在。

- [ ] **P0-3 downloads.json 损坏不再静默清空**
  - 现状：[load_records](src/download.rs#L2151) 用 `unwrap_or_default()`，文件一坏历史记录全没；[save_records](src/download.rs#L2159) 直接覆盖写。
  - 做法：解析失败先把原文件改名 `downloads.corrupt-<时间>.json`，再按数组逐条 salvage；写入改临时文件 + `rename` 原子替换。
  - 验收：手工截断 JSON 后启动，能救的记录还在，坏文件留档，日志有记录。

- [ ] **P0-4 config.json 防抖 + 原子写**
  - 现状：[on_ai_field_edited](src/pages/settings.rs#L257)、工具路径、目录输入都是每次 `Change` 调 [Config::save](src/config.rs#L191)；`std::fs::write` 直接覆盖。
  - 做法：300~500ms 防抖，关窗 / 失焦 flush；临时文件 + `rename`；写失败在状态栏提示一次，不只进日志。
  - 验收：连续输入只落盘一次；关窗立即落盘；模拟写入失败能看到提示。

- [ ] **P0-5 工具路径解析移出按键路径**
  - 现状：[on_tool_edited](src/app.rs#L1608) 每个字符同步走 `resolve_user_path` -> `which`，逐字符扫 PATH；PATH 很长或含网络盘时界面会顿。
  - 做法：编辑期间只更新文本，防抖 300ms 或失焦后再解析并写配置；检测放到后台。
  - 验收：长 PATH 下连续输入 20 个字符不卡顿；状态栏只在解析完成后更新一次。

- [ ] **P0-6 has_files 补上 transcript**
  - 现状：[has_files](src/download.rs#L191) 只看 video / audio / summary；只剩转写文件的记录会被判「没落文件」而不保存。
  - 做法：加入 `transcript`，并补一条「只有 transcript」的单测。
  - 验收：删掉音视频后重跑转写，记录仍保留。

- [ ] **P0-7 clean_title 处理 Windows 保留名与截断后的尾随点**
  - 现状：[clean_title](src/download.rs#L2108) 没处理 `CON` / `NUL` / `AUX` / `COM1` / `LPT1` 等保留设备名；先 trim 再截 80 字符，截断后可能以点或空格结尾。
  - 做法：保留名加 `_` 前缀；截断后再次 trim 尾随点 / 空格；补单测。
  - 验收：标题为 `CON` / `NUL` / `COM1` / 末尾带点的用例都能成功建目录。

- [ ] **P0-8 转换页 ffprobe 补 120 秒超时**
  - 现状：[convert::probe_source](src/convert.rs#L245) 用裸 `Command::output()`，没有超时；[README](README.md#L231) 却宣称「ffprobe / mediainfo 单文件 120 秒」。
  - 做法：复用 [probe::run](src/probe.rs#L157) 的超时与管道读取逻辑，或抽公共 process helper；超时 kill 子进程。
  - 验收：假 ffprobe 挂起时 120 秒内返回错误；README 与实际行为一致。

- [ ] **P0-9 工作线程 panic 写入日志**
  - 现状：[spawn_job](src/download.rs#L291) 与 [spawn_batch](src/convert.rs#L476) 用 `catch_unwind` 把 panic 变成一句「线程异常退出」，位置与堆栈都丢了；GUI 没有控制台。
  - 做法：启动时 `set_hook` 把 message + location + backtrace 写进日志；`catch_unwind` 的 payload 也记下来。
  - 验收：故意 panic 的任务在日志里有完整位置与原因。

- [ ] **P0-10 下载 / 转写失败的半成品与记录一致性**
  - 现状：下载失败时 `record` 可能已有 folder / 部分文件；转写失败后记录里的 `transcript` 指针可能指向旧文件。
  - 做法：明确「记录只在文件真正落盘后更新」；失败时回滚未完成字段；重下沿用原目录时先确认旧文件状态。
  - 验收：失败任务不会在下载管理里显示「存在」；补下成功后记录字段与磁盘一致。

---

## P1 架构与并发 (分阶段)

- [ ] **P1-1 用事件通道替换 100ms 轮询**
  - 现状：[下载页](src/pages/download.rs#L657) 与 [转换页](src/pages/convert.rs#L1082) 各自定时轮询 `Arc<Mutex<...>>`，再靠 `job_counter` 与 `result.take()` 处理旧任务与只收一次结果。
  - 做法：生产端发 `JobEvent { id, kind, phase, progress, detail, result }`，高频进度用 `watch` 合并，完成事件只发一次；UI 侧一个 await 循环，事件到达才更新。
  - 验收：空闲时没有定时器唤醒；取消 / 完成 / 失败三条路径都有状态机单测；旧任务事件按 id 丢弃。

- [ ] **P1-2 抽页面状态：先设置，再信息、下载、转换**
  - 现状：[AppView](src/app.rs#L515-L657) 近 100 个字段，四页控件实体、任务状态、配置、主题全混在一起；`pages/*.rs` 只是 `impl AppView` 的分文件。
  - 做法：阶段 A 搬设置页 (依赖最少)，B 信息页，C 下载页，D 转换页；每页持有自己的控件与局部状态，`AppView` 只留页面枚举、顶栏、状态栏、`Config`、`WhisperService`、`Palette`。
  - 验收：每页 render 接收 `&mut PageState`；`AppView` 字段降到 40 以下；页面状态可单独构造。

- [ ] **P1-3 统一任务生命周期**
  - 现状：`download_job` / `download_cancelled` / `convert_active_job` / `convert_pausing` 等状态散落，语义靠注释维持。
  - 做法：抽 `JobSession { id, state, control }`，提供 `start` / `poll` / `cancel` / `finish`，下载与转换共用；「终止中」成为显式状态。
  - 验收：取消后拒绝新任务、旧结果不覆盖新任务、完成只收尾一次，均有单测。

- [ ] **P1-4 进度模型显式化**
  - 现状：下载固定 2%~70% 线性、转写 74、总结 88；多流按字节总和；未知总量时靠不确定态。
  - 做法：把阶段权重写成常量并注释依据；无总量时保持不确定态；不要让「完成」提前到 100 再等收尾。
  - 验收：进度单调不回退；未知总量时进度条不假装确定。

---

## P1 下载与集成健壮性 (保留双轨)

- [ ] **P1-5 抖音解析隔离成 provider**
  - 现状：[download.rs](src/download.rs#L1402) 里 `douyin_*` 约 400 行与主流程混在一起，改分享页规则要动下载编排。
  - 做法：新建 `src/providers/douyin.rs`，暴露 `fetch(url, cookies) -> Video`；`_ROUTER_DATA` 截取、`playwm` -> `play`、cookie 选择都做成纯函数；主流程只按 host 分派。
  - 验收：至少 3 份脱敏 HTML fixture (普通视频 / 图文 / 无视频) 进仓库；provider 单测不联网。

- [ ] **P1-6 自研 HTTP 下载器补齐工程能力**
  - 现状：[download_stream_http](src/download.rs#L1244) 无续传、无代理、固定 2 秒重试；失败原因里的签名 URL 会原样落盘。
  - 做法：`.part` + `Range` (同任务内重试优先)、`HTTPS_PROXY` / `ALL_PROXY`、指数退避 + 429 的 `Retry-After`；日志只留 host、格式号与状态码。
  - 验收：服务端支持 Range 时中断续传不从头开始；代理环境变量生效；日志 grep 不到 `upsig=` / `e=` 等签名参数。

- [ ] **P1-7 站点分派规则表格化并测试**
  - 现状：[stream_referer](src/download.rs#L981) 返回 `Option<&'static str>`，按 host 后缀判断，规则散在注释里。
  - 做法：明确表格：B 站 -> 自研 + Referer；抖音 -> 自研 + Referer；m3u8 / mpd -> crate；其它 -> crate。补 host 边界单测。
  - 验收：`evilbilibili.com` 不命中；新增站点只改表。

- [ ] **P1-8 抖音失败提示先解释再报错**
  - 现状：用户先看到英文 `Fresh cookies ...`，会误以为 cookies 过期；实际上多半是提取器已知故障。
  - 做法：识别这条错误后，状态栏先提示「yt-dlp 抖音提取器已知故障，正在走分享页兜底」，失败时再把两条原因一起给出。
  - 验收：抖音解析失败时，用户第一眼看到的是中文兜底说明。

- [ ] **P1-9 yt-dlp 版本与更新策略**
  - 现状：yt-dlp 由 crate 自动下载或用户自带，版本不受 `Cargo.lock` 约束；提取器坏了没有版本提示。
  - 做法：记录当前 yt-dlp 版本到日志；启动或失败时检查可用更新，只提示不自动升级；README 写清升级路径。
  - 验收：日志能看出这次跑的是哪个 yt-dlp；升级步骤有文档。

---

## P1 测试与门禁

- [ ] **P1-10 新增 utils/check.ps1**
  - 内容：`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`；UTF-8 BOM；逐项打印并通过退出码汇总。
  - 边界：**不装 pre-push hook** (已确认)；不依赖 Actions。
  - 验收：一条命令跑完三件套，失败时非 0；README 的部署流程提一句。

- [ ] **P1-11 编排层单测**
  - 覆盖：取消落在每个阶段边界、旧任务事件丢弃、完成只收尾一次、暂停 / 中止 / 继续、输出路径碰撞、失败清理。
  - 做法：把纯状态机抽出来，UI 只做事件到字段的映射。
  - 验收：不启动 GUI、不联网即可跑。

- [ ] **P1-12 假服务集成测试**
  - 做法：用 `std::net::TcpListener` 起本地 HTTP server，模拟正常 / 提前断开 / 403 / Range；用假 ffprobe / ffmpeg 脚本或注入替身，覆盖下载 -> 合流 -> 记录的最小链路。
  - 验收：`cargo test` 默认执行，不依赖网络与真实 ffmpeg。

- [ ] **P1-13 保留 5 个 ignored E2E 并写清触发条件**
  - 现状：[download](src/download.rs#L2464) 3 条、[probe](src/probe.rs#L628) 1 条、[convert](src/convert.rs#L1256) 1 条，都要真 URL / 真文件。
  - 做法：README 列明环境变量、产物核对点与建议的 `--test-threads=1`。
  - 验收：新机器照文档能跑通至少一条。

---

## P2 构建与依赖

- [ ] **P2-1 增加 release profile**
  - 做法：`lto = "thin"`、`codegen-units = 1`、`strip = "symbols"`，`opt-level` 在 3 与 s 之间实测体积 / 帧率后二选一；**不要 `panic = "abort"`**，`catch_unwind` 依赖 unwind。
  - 验收：记录改前 / 改后的产物体积与启动时间，写进 AGENTS 或 README。

- [ ] **P2-2 rust-toolchain.toml**
  - 现状：`rust-version = "1.88"` 只在 Cargo.toml 与 README；实际编译用的是 1.96.1。
  - 做法：固定发布工具链，`rust-version` 作为 MSRV 单独说明两者关系。
  - 验收：新机器 `cargo build` 不因工具链漂移失败；MSRV 有验证方式。

- [ ] **P2-3 git rev 依赖策略**
  - 现状：[Cargo.toml](Cargo.toml#L18) 锁 `gpui-kit-skeuomorph` 的 rev，无 tag、无 vendor。
  - 做法：上游打 tag 则改 tag；否则保留 rev + 在 AGENTS 写升级步骤；评估 `cargo vendor` 是否值得。
  - 验收：断网或上游改名时，构建失败原因可读。

- [ ] **P2-4 依赖体积审计**
  - 做法：`cargo tree -d` 去重、`cargo bloat` 看 top、检查 gpui 的 features 是否多拉；把 879 个包整理成结论。
  - 验收：有一份可复查的清单，不只停留在「感觉重」。

---

## P2 数据与边界

- [ ] **P2-5 config / downloads 加 schema 版本**
  - 做法：文件顶层加 `version`，读旧文件走迁移，写新文件带版本；不认识的版本给出提示。
  - 验收：旧配置能读；未来改字段有明确迁移点。

- [ ] **P2-6 长路径与非法文件名兜底**
  - 做法：超过 260 字符、结尾点 / 空格、保留名在 [clean_title](src/download.rs#L2108) 与建目录处统一处理；必要时用 `\\?\` 前缀。
  - 验收：构造 300 字符标题仍能落盘。

- [ ] **P2-7 API Key 与日志脱敏**
  - 现状：API Key 明文存 `config.json`；日志会记完整视频 URL 与查询参数。
  - 做法：README 明示明文存储；可选 DPAPI；日志去掉 query 中的签名 / tracking 参数与 cookie 值。
  - 验收：日志 grep 不到 key、cookie 与签名参数。

- [ ] **P2-8 日志轮转失败可见**
  - 现状：[logger.rs](src/logger.rs#L72) 的 `rename` 失败时静默继续写超大文件。
  - 做法：失败记一条 ERROR 并回退到截断或换名。
  - 验收：锁住日志文件时轮转失败有记录。

---

## P2 文档

- [ ] **P2-9 README 拆分**
  - 保留：标题、简介、当前版本、部署流程、使用说明、常见问题、最近 2~3 个版本。
  - 迁出：内部设计与踩坑档案 -> `docs/internals.md`；完整历史 -> `CHANGELOG.md`；新增 `AGENTS.md` (构建、`check.ps1`、截图核对、下载双轨、版本 bump)。
  - 验收：README 小于 20 KB；AGENTS 能让新 agent 直接开工；链接无死链。

- [ ] **P2-10 版本号单一来源校验**
  - 现状：`Cargo.toml` 是唯一来源，但 README 的「当前版本」靠人工同步。
  - 做法：`check.ps1` 比对 `Cargo.toml` 的 version 与 README「当前版本」；不一致直接失败。
  - 验收：只改 `Cargo.toml` 不改 README 时 check 失败。

- [ ] **P2-11 消除文档漂移**
  - 做法：逐条核对「120 秒超时」「已存在跳过」「重试两次」「抖音兜底」等声明；能写成测试的写成测试，写不成的在 README 标明适用范围。
  - 验收：README 里每条「会超时 / 会跳过 / 会重试」都能对应到代码或测试。

- [ ] **P2-12 记录双轨下载的决策**
  - 做法：在 `docs/internals.md` 写清为什么抖音不用 yt-dlp 子进程 (附上游 issue 链接与日志证据)，以及 B 站为什么走自研 Referer 通道。
  - 验收：后来者不会再把这条建议提一遍。

---

## P2 产品与 UX

- [ ] **P2-13 打开日志 / 复制完整错误**
  - 现状：状态栏单行 [truncate](src/app.rs#L1774)，长错误看不全，只能自己去翻日志。
  - 做法：错误右侧加「查看日志」，或右键「复制错误」；任务失败后两次点击内能看到完整原因。
  - 验收：构造一条超长错误，能从界面看到全文。

- [ ] **P2-14 单实例**
  - 做法：`CreateMutexW` + 激活已有窗口；`--config-dir` 不同则允许多实例，避免抢 Whisper 端口与配置。
  - 验收：双击两次只有一个窗口，第二次聚焦已有窗口。

- [ ] **P2-15 下载队列**
  - 现状：同时只能一个任务；终止后要等后台收尾，期间「开始」禁用。
  - 做法：队列 + 每项状态，或至少把「终止中」做成显式进度与禁用原因。
  - 验收：连续粘贴 3 个链接可以排队，界面不假装空闲。

- [ ] **P2-16 可中断的转写 / 总结**
  - 现状：HTTP 请求发出后只能等 900 / 180 秒；终止后旧任务仍占着 Whisper 与「开始」按钮。
  - 做法：换可取消的 HTTP 客户端，或把请求放到可放弃的线程并立即释放 UI 任务；至少显示「正在收尾」。
  - 验收：终止后新任务无需等待旧任务跑完。

- [ ] **P2-17 快捷键与焦点**
  - 做法：Ctrl+Enter 开始、Esc 终止、Ctrl+L 聚焦链接、Ctrl+O 选择文件；避免与输入框冲突。
  - 验收：不碰鼠标能完成一次下载。

- [ ] **P2-18 状态栏文案节流**
  - 现状：AI 设置每敲一个字符就「AI 设置已保存」，工具路径每键也改状态栏。
  - 做法：配合 P0-4 的防抖，一次编辑只提示一次。
  - 验收：连续输入时状态栏不闪烁。

---

## 不做 / 已否决

- **不用 yt-dlp 子进程抓抖音**：上游 Douyin 提取器在 web detail JSON 处返回空，`Fresh cookies` 是误导性报错；日志与 [#16867](https://github.com/yt-dlp/yt-dlp/issues/16867)、[#17464](https://github.com/yt-dlp/yt-dlp/issues/17464) 都能复现。保留 `_ROUTER_DATA` 分享页兜底。
- **不装 pre-push hook**：只提供 `utils/check.ps1`，手动执行。
- **暂不恢复 GitHub Actions**：私有仓库会消耗额度；等公开后再评估。
- **不一次性重写页面架构**：按 P1-2 分页迁移。
- **不设 `panic = "abort"`**：现有 `catch_unwind` 依赖 unwind；除非先移除它。

## 建议顺序

1. P0 全部：先保证不丢数据、不留下半截产物。
2. P1-3 + P1-11：先把任务状态机与对应单测立起来，后面重构才有对照。
3. P1-10 + P1-12：本地门禁与假服务集成测试，补上回归网。
4. P1-1 / P1-2：事件通道与分页重构，按设置 -> 信息 -> 下载 -> 转换迁移。
5. P1-5 ~ P1-9：抖音 provider 隔离与下载器硬化。
6. P2：构建、文档、UX 按实际痛点穿插。
