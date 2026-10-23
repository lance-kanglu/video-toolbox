# TODO

> 2026-10-23 二次项目评审整理。这里只记待办，不代表已经实现。
> 评审基线：`cargo test` 114 通过 / 5 ignored / 0 失败，`cargo fmt --check` 与 `cargo clippy --all-targets -- -D warnings` 均干净。
> 上一轮 TODO 的 26 项已全部落地并清空；本轮只记**当前代码里逐条核实过**的新问题。

## 优先级

| 级别 | 含义 |
| --- | --- |
| P0 | 会丢数据、骗用户或留下垃圾，先修 |
| P1 | 隐蔽 bug 或承诺与实现不符，紧随其后 |
| P2 | 体验与工程债，按需推进 |

---

## P0 正确性与数据安全

- [x] **P0-1 终止下载时把已落盘产物的记录整包丢弃**
  - 现状：`terminate_download` 在 `request_cancel()` 后立刻 `self.download.session.finish()` (src/pages/download.rs:1031)；`SessionCore::finish` 同时清掉 `active` 与 `terminating` (src/session.rs:43-46)，下一轮轮询 `JobSession::poll` 因 `active() != Some(id)` 直接 `Ignore` (src/download.rs:368)，`guard.result.take()` 取出的 `JobOutcome` (含 `record`) 随分支丢弃。后台 `execute` 明明保留了产物：`Err(RunError::Cancelled) => JobOutcome { record: record.has_files().then_some(record), .. }`。
  - 风险：在转写 / 总结阶段点终止时，已下好的 `downloads\<标题>\video.mp4` / `audio.m4a` 永远进不了 `downloads.json`，下载管理里查不到、补下也没入口，只剩磁盘孤儿文件。
  - 做法：终止时**不要**调 `finish()`，保持 `terminating` 走 `PollAction::WaitForResult`，等 result 抵达后由 `absorb_outcome` 收下 record 再收尾——这正是 `WaitForResult` (src/download.rs:371-374) 与 `absorb_outcome` 的 `outcome.cancelled` 分支 (src/pages/download.rs:988) 的本意。
  - 验收：在「正在总结」阶段点终止，下载管理里仍有该条记录，音视频文件与记录字段一致；`WaitForResult` 与 `absorb_outcome` 的 cancelled 分支在产品路径可达 (补一条假服务用例)。

- [ ] **P0-2 失败清理会删掉「已完整下载、尚未入账」的产物**
  - 现状：`record.audio = audio_path.clone()` 直到所有下载步骤结束之后才赋值 (src/download.rs:1013)，而合流在它之前 (src/download.rs:985-1002)；失败收尾按记录反推保留：`keep = [record.video, record.audio, transcript, summary]`，不在 keep 里的一律 `remove_file` (src/download.rs:2370-2401)。
  - 风险：① 合流失败时已下完的 `audio.*` 一并被删；② 合流格式任务里音频步骤失败或取消时，已下完的 `video_stream.*` 被删；用户只能整单重下，白烧带宽。P0-1 叠加后「记录与磁盘一致」这条自我承诺并不成立。
  - 做法：每完成一步立刻写 `record.*` (或给 `cleanup_partial_download` 一份「本次已完成产物」清单)，让清理边界与真实产物对齐。
  - 验收：假 ffmpeg 合流失败后目录里仍留有完整 `audio.*`；取消落在「音频已完、未入账」的窗口时同样不误删。

- [ ] **P0-3 转换页字幕提取无超时、也不响应中止**
  - 现状：`extract_subtitle` 用裸 `command.output()` 无限阻塞等 ffmpeg 退出 (src/convert.rs:682)，函数签名里只有 `state` 用于回显，全程不看 `cancel` 标志；子进程句柄不外泄，UI 无法 kill。探测侧同款操作有 120 秒超时 (`probe::run`)，这里裸奔。
  - 风险：源文件在网络盘卡死或 ffmpeg 挂起时，行永远停在「转换中」，「中止」按钮按了没有作用，整个批次会话永不结束。
  - 做法：复用 `probe::run` 的「限时 + kill + wait」封装执行提取，并在等待循环里轮询 cancel；超时口径写进文档与单测。
  - 验收：假 ffmpeg 挂起时 120 秒内返回错误并 kill；提取期间点中止能在秒级返回。

- [ ] **P0-4 半成品被当成「已完成」永久跳过，退出后还留孤儿 ffmpeg**
  - 现状：跳过判定只看「存在且非空」：`output_ready` 是 `metadata().len() > 0` (src/pages/convert.rs:1474)；输出直接写最终文件名，`Child` 持有在 `run_job` 栈上，std 的 `Child` Drop 不会终止子进程，退出时 detach 的批量线程与 `TempFile` 守卫都不会跑 (src/convert.rs:553、634-640)。
  - 风险：关窗 / 崩溃 / 强杀后：① ffmpeg 继续在后台烧 CPU 写盘；② 重启再跑同一任务时两个 ffmpeg 写同一输出；③ `video-toolbox-sub-*.srt` 残留 %TEMP%；④ 留下的非空半成品 MP4 (moov 都没写) 被「已存在，跳过」永久当成完成，用户误信成功后删源文件即真丢数据。
  - 做法：输出先写 `*.part`，成功后改名；跳过判定只认改名后的文件；给 `Child` 加 kill-on-drop 守卫并在应用退出路径收尾。
  - 验收：强杀进程后重启，同一任务不会被跳过；目录里不留 `.part` 与孤儿 ffmpeg。

---

## P1 架构与并发

- [ ] **P1-1 终止即释放会话，新任务与旧线程并发抢目录与 Whisper**
  - 现状：`idle_for_new_job` 的注释写「必须等它把结果交回来，否则新任务会和它抢同一个 Whisper 服务」，实现却是 `session.active().is_none()` 就放行 (src/pages/download.rs:755-766)，`finish()` 之后恒真，「正在终止上一个任务」分支不可达；`form_section` 注释引用的字段名 `download_session` 根本不存在 (src/pages/download.rs:553-556)。
  - 风险：旧线程 (转写最长 900 秒、元数据 600 秒、工具安装无超时) 与新任务并发：写同一个 `downloads\<标题>\` 目录、共用 `Arc<WhisperService>` (新任务 `ensure_server` 可能杀掉旧任务正在用的服务)、并发装同一个 `bin_dir`；`whisper_service.abort()` 还只在 UI 快照 `phase == Transcribing` 时触发，且 `try_lock` 失败即静默放弃。
  - 做法：要么把释放会话推迟到旧线程交回结果，要么给旧任务的输出目录与 Whisper 实例做隔离；注释改成与实现一致。
  - 验收：终止后立刻重下同一 URL，不会出现两个任务写同一目录；「可开始新任务」的提示与真实放行时机一致。

- [ ] **P1-2 下载成功判据只看字节数，空文件 / HTML 错误页会被记成成品**
  - 现状：完整性校验只有 `total > 0 && done != total` (src/download.rs:1629-1634)；chunked / 200 响应 `content_length()` 为 `None` 时 `total = 0`，校验被整体跳过；`Ok(FetchOutcome::Done(bytes))` 不校验最小长度、Content-Type 或媒体魔数，直接 rename 入账 (src/download.rs:1752-1760)。
  - 风险：签名失效 / 防盗链的 CDN 回 200 + 空体或 XML/HTML 错误页时，`audio.m4a` / `video.mp4` 是垃圾文件却被记成「下载完成、存在」，用户直接被骗；只有走 ffmpeg 合流的路径间接挡了一层。
  - 做法：成功判据加上非空 + 关键魔数 (`ftyp` / `ID3` / `OggS` 等) 或 ffprobe 一次探测；不合法就当作失败并清理。
  - 验收：假服务器回 200 + 空体 / HTML 时下载报失败，目标文件不留在记录里。

- [ ] **P1-3 错误串脱敏断线，日志与状态栏会漏出签名 URL 与 API Key**
  - 现状：下载器路径过了 `redact_urls` (src/download.rs:1428、1483)，但 yt-dlp stderr 原样进错误 (src/download.rs:1973-1979)、`douyin_fallback_error` 拼入未脱敏的 `original` (src/download.rs:1926-1930)、`ai.rs` 同一次失败里日志脱敏而 `last_error` 不脱敏 (src/ai.rs:85)、`logger::info` 直接记 `config.chat_endpoint()` (src/ai.rs:41)。CHANGELOG.md:13 声称「API Key / cookies / URL 查询参数脱敏」，代码里只有 URL 查询串这一项。
  - 风险：违反项目自己的红线「日志与状态栏不得写入 URL 查询参数 / API Key」；yt-dlp 报错常带签名链接，AI 网关地址常把 key 放 query。
  - 做法：所有进入 `RunError::Failed` / `JobOutcome.error` 的字符串在 `execute` 出口统一过 `redact_urls`，`ai.rs` 两处补齐；把脱敏下沉到 `logger::write` 出口兜底，并把 CHANGELOG 的表述改成实际保障范围。
  - 验收：日志与状态栏 grep 不到 `?` 后的查询串、`Bearer ` 与 `sk-`；补一条单测钉住 `redact_urls` 的输入输出。

- [ ] **P1-4 高于当前 schema 版本的配置会被降级改写，未知字段物理删除**
  - 现状：`load` 只 warn「未知字段将被忽略」(src/config.rs:160-166)，但 `save()` 无条件写 `version: CONFIG_VERSION` (src/config.rs:208-210)，serde 解析时未知字段早已丢弃；`downloads.json` 同型：`RecordsFile::new` 固定写 `RECORDS_VERSION` (src/download.rs:2507-2509)。
  - 风险：用旧版本程序打开新版配置后改任意一项设置 (400ms 防抖自动落盘)，新版引入的设置项全部被抹掉、版本号被降级，告警文案还在误导用户「只是忽略」。
  - 做法：`version > 当前` 时改为只读或另存备份，拒绝覆盖原文件；文案改成「保存会删除未知字段」。
  - 验收：手工把 `version` 改成 99 后改一项设置，原文件的未知字段仍在且版本号没被降级。

- [ ] **P1-5 配置文件损坏或读不到时静默重置为默认，随后覆盖原件**
  - 现状：`read_to_string` 失败被 `if let Ok` 吞掉 (src/config.rs:154-158)；`salvage` 整体失败直接 `return Self::default()` 且不写 `load_warnings` (src/config.rs:312-315)。对照下载记录侧有 `preserve_corrupt_records` 留档，配置侧什么都没有。
  - 风险：API Key、工具路径、下载目录看似「被清空」，用户改任一设置即把默认值持久化覆盖原 config.json，原配置无备份。
  - 做法：读取失败 / 整体解析失败时写 `load_warnings` 并把坏文件改名留档 (如 `config.json.bak-<时间>`) 再谈保存。
  - 验收：手工截断 config.json 后启动，界面有提示、坏文件留档、默认配置不自动覆盖原件。

- [ ] **P1-6 损坏记录留档失败时仍被抢救结果覆盖，未救回的部分永久丢失**
  - 现状：`let backup = preserve_corrupt_records(path);` 之后无论 `backup` 是否为 `None` 都执行 `save_records(path, &records)` (src/download.rs:2469-2484)，注释却写「坏文件已经留档」。
  - 风险：改名失败 (文件被占用 / 权限) 时原始损坏文件被抢救出的子集直接覆盖，`salvage_records` 救不回的记录连同原件一起消失。
  - 做法：`backup == None` 时跳过写回 (或先复制一份再覆盖)。
  - 验收：锁住 downloads.json 时模拟损坏，原件仍在，日志明确写出「留档失败」。

- [ ] **P1-7 转换页 ffmpeg 主执行无超时、无停滞检测，转换会话缺兜底收尾**
  - 现状：`run_job` 的等待循环只有「进程退出」与「用户中止」两个出口 (src/convert.rs:816-831)；「暂停」语义是「当前文件跑完才停」，等于永远停不下来。UI 侧 `ConvertSession` 只在 `poll(finished=true)` 时清 `active`，轮询循环一旦提前退出 (锁中毒时 `let Ok(guard) = state.lock() else { return false }`，src/pages/convert.rs:1300-1302) 就没有任何入口调 `session.finish()`，此时 `abort_convert` 的 `request_abort()` 返回 `false` 且无提示。
  - 风险：批次卡死后界面永久停在「正在中止转换…」或「开始」禁用态，只能重启程序。
  - 做法：按「输出字节 / 进度行持续 N 分钟无增长」做停滞看门狗，超时 kill 并报「转换停滞」；轮询循环的非 Finish 出口强制 `session.finish()`，`pause` / `abort` 的拒绝分支回显原因。
  - 验收：假 ffmpeg 卡住时看门狗能收尾并解锁界面；构造锁中毒路径后「开始」仍可再点。

- [ ] **P1-8 文档与代码互相矛盾的三处口径**
  - 现状：① rust-toolchain.toml:1-2 注释写 `rust-version = "1.88"` 与 `cargo +1.88 check`，实际 Cargo.toml 是 `1.95`、AGENTS.md 写 `cargo +1.95`；② `tests/fixtures/douyin/README.md:11` 自称「域名、ID、作者与标题都已脱敏」，`normal.html` 里却是 19 位真实形态 `aweme_id`、「瑜伽老师JJ」「肩颈脊椎友好的五个动作」与 `aweme.snssdk.com`；③ `utils/check.ps1:1` 自称「三件套 / 三项」，实际跑四项 (含版本一致性)。
  - 风险：按注释装 1.88 验证 MSRV 必然编译失败；真实内容随仓库分发且后续贡献者以为可以照此保留；维护者误以为没有版本一致性门禁。
  - 做法：三处分别改成 1.95 / 明显占位值 (`aweme_id` 全 0、昵称「作者A」、域名 example.com，结构不变) / 四项并点名版本一致性。
  - 验收：`cargo +1.95 check --all-targets` 与文档一致；fixture 里 grep 不到真实昵称、标题与 19 位 ID；check.ps1 注释与 AGENTS 口径一致。

---

## P2 工程债与体验

- [ ] **P2-1 yt-dlp 参数注入面：url 未校验 scheme、未加 `--` 分隔**
  - 现状：`--dump-single-json` 等参数之后直接 `command.arg(url)` (src/download.rs:1957)，输入框不做 scheme 校验 (src/pages/download.rs:792-796)。
  - 风险：粘贴进输入框的以 `-` 开头的任意文本会被 yt-dlp 当选项解析，如 `--config-location=\\host\share\cfg` 可加载远端配置。
  - 做法：入口强制 `http(s)://` 前缀，yt-dlp 参数末尾加 `--` 再传 url。
  - 验收：`--version` 之类的输入被判定为非法链接；单测覆盖两条。

- [ ] **P2-2 首次下载工具无超时、不可取消**
  - 现状：`ensure_binaries` 整体裸 `await` (src/download.rs:2099-2153)，既没有 `timeout` 也不看 `check(control)`，其后才有取消检查。
  - 风险：下载源卡住时任务永远停在「首次使用，正在下载 yt-dlp…」，点「终止」要等安装返回才生效。
  - 做法：安装步骤套超时，安装循环里看取消开关。

- [ ] **P2-3 下载记录的并发与路径边界**
  - 现状：① `unique_folder` 是 `exists()` 后建目录，999 次后回退到已存在的那个 (src/download.rs:2434-2447)；② 记录 id 是毫秒时间戳，失败回退 `unwrap_or(0)` (src/download.rs:183-186)，`upsert` 按 id 替换 (src/pages/download.rs:76)；③ `downloads.json.tmp` / `transcript.txt.tmp` 固定名 (src/download.rs:2635、1152-1154)；④ 补转写 / 补总结不建目录，`folder` 为空时产物写进 CWD 并记录相对路径 (src/download.rs:537-543、1126-1135)。
  - 风险：同毫秒或时钟回拨时 `upsert` 替换掉旧记录行；双实例或旧线程交错写临时文件会 `rename` 到半截 JSON；`folder` 异常时转写结果落到 exe 目录。
  - 做法：`create_dir` 原子失败重试替代 `exists()`，不要回退到已存在目录；id 改进程内自增 + 时间戳；临时名带 pid / 随机后缀；入口校验 `folder` 非空且在下载根目录内。

- [ ] **P2-4 补下链路的两处缺口**
  - 现状：① crate 通道的进度靠 `DownloadEvent`，但 `forward_events` 只在 `run_download` 订阅 (src/download.rs:838)，`redownload` 没起转发任务；② 视频分支没有「换容器扩展名时删旧文件」的处理，音频分支有 (src/download.rs:780-784)，输出还固定成 `video.mp4`。
  - 风险：补下落到 crate 通道时进度条冻在 2%；旧记录是 `video.webm` 而补下得到 `video.mp4` 时一目录两份大文件。
  - 做法：进度订阅挪到两处共用的初始化；视频分支照音频分支删掉扩展名不同的旧 `record.video`。

- [ ] **P2-5 Mutex 中毒时结果被静默丢弃，panic 兜底被自己废掉**
  - 现状：`if let Ok(mut guard) = state.lock()` (src/download.rs:433、2262)、`let Ok(guard) = state.lock() else { return false }` (src/pages/download.rs:903)、`logger::write` 同款 (src/logger.rs:107)。
  - 风险：任务线程 panic 时若正持锁，收尾写不进 result、日志永久静默，界面停在「下载中」，恰是注释要防的场景。
  - 做法：`lock().unwrap_or_else(PoisonError::into_inner)` 收编毒化锁。

- [ ] **P2-6 logger 的 panic hook 与写路径共用一把非重入锁**
  - 现状：hook 里调 `error()` 会再次 lock 同一把 `Mutex` (src/logger.rs:71-93)；轮转失败的回退名 `video-toolbox.{stamp}.log` 从不清理 (src/logger.rs:139-152)。
  - 风险：panic 发生在 `write` / `rotate` 持锁期间会死锁；回退路径无限积累时间戳备档，违背「只留一份旧档」。
  - 做法：写路径收编毒化锁，hook 内改 try_lock 或无锁直写；回退文件也遵守保留份数。

- [ ] **P2-7 表格委托的三处细节**
  - 现状：① 右键菜单闭包捕获弹出瞬间的 `row_ix` (src/app.rs:500-518、src/pages/download.rs:300-341)；② `DownloadsTable::upsert` 不调 `apply_sort()`，新记录悬在表尾而列头仍显示排序图标 (src/pages/download.rs:76-87)；③ 下载 / 转换表的 `column()` 每次返回写死的默认宽度，`refresh` 后列宽弹回 (信息表已有 `widths` 保存机制，这两表缺失)。
  - 风险：开了排序后右键删除可能删错行；排序视图与实际行序不符；拖好的列宽每次下载完成就弹回。
  - 做法：菜单闭包改捕获稳定标识 (`record.id` / `path`) 点击时再解析；`upsert` 后 `apply_sort()`；列宽保存机制抽公共件套到另两张表。

- [ ] **P2-8 UI 线程的同步 IO 与每帧全量克隆**
  - 现状：下载表每格渲染都做 `path.is_file()`，排序键是带 IO 的 `String` (src/pages/download.rs:175-177、274-279)；每个信号 tick 都 `guard.echo.clone()` 与 `rows().to_vec()` (src/pages/convert.rs:1306、1349)；`save_downloads` / `flush_config_save` / `auto_tool` 的 PATH 扫描都在主线程，而 `on_tool_edited` 特意把同样的工作丢到后台并防抖 (src/app.rs:1003-1014)。
  - 风险：记录多时每次重绘几十次 stat，长批次里回显几百 KB 逐 tick 拷贝呈 O(n²)；网络盘下任务收尾卡顿主线程。
  - 做法：存在性在载入 / 收尾时算一次缓存；先比 `echo_revision` 再 clone；写盘与 PATH 扫描统一走 `background_spawn`。

- [ ] **P2-9 粘贴只看首行，抖音分享文案识别不出链接**
  - 现状：`clipboard_link` 是 `text.lines().next()?` 只取第一行判断前缀 (src/pages/download.rs:1219-1222)，测试还固化了首行行为。
  - 风险：抖音分享文案首行是「复制打开抖音…」，链接在后面，点「粘贴」会报「剪贴板里没有可识别的视频链接」，而本项目明确支持抖音分享页。
  - 做法：按行扫描找第一条 `http(s)://` 前缀的行，并补一条多行剪贴板用例。

- [ ] **P2-10 转换完成文案漏统计「已跳过」，窄窗口列宽下限会撑破可用宽度**
  - 现状：`convert_counts` 对 `Skipped` 不计数 (src/pages/convert.rs:1392-1410)，文案只报 done/failed/cancelled/pending；`equal_column_width` 用 `max(MIN_COLUMN_WIDTH)` 做下限 (src/pages/mod.rs:94-102)，最小窗口下 3 列下限之和超过可用宽度。
  - 风险：一批 10 个文件 3 个跳过时文案对不上总数；窄窗口下「执行操作 / 画质」等控件被裁切。
  - 做法：`convert_counts` 增加 skipped 并进文案；下限只用于防止零宽，超宽时整体等比收缩。

- [ ] **P2-11 样板重复：孪生禁用按钮、双 undo 栈、双轮询循环**
  - 现状：组件库禁用态构造时定死 (src/icon_toggle.rs:2-3)，于是每对按钮都养一个禁用孪生实体 (下载页 3 对、转换页 5 对)；删除 / 撤销语义在 `EntriesTable` 与 `DownloadsTable` 各写一遍；「快照 - 等待」轮询循环在下载页与转换页几乎相同。
  - 风险：改样式要同步改两处，undo 修 bug 要修两次。
  - 做法：封装 `enabled_pair()` 或推动组件库支持运行时 `disabled`；undo 栈与轮询循环抽成泛型小件 (`session.rs` 已是好的开始)。

- [ ] **P2-12 网络侧的健壮性欠账**
  - 现状：① `read_to_string().unwrap_or_else(|_| String::new())` 响应体无上限，读失败吞成空串 (src/ai.rs:91-94、src/whisper.rs:85-88)；② 重试忽略 `Retry-After`，5xx 一律重试满 3 次 (src/ai.rs:62-65)；③ `redact_urls` 只裁查询串，不处理 `user:pass@host` 的 userinfo (src/net.rs:20-31)，`host_of` 反而有去凭据逻辑，两函数口径不一致；④ ffmpeg 进度里的 `INT64_MIN` 哨兵值让剩余时间变成天文数字 (src/convert.rs:939-981)。
  - 做法：按 Content-Length 或固定上限截断体读；读 `Retry-After` 并只重试 429/502/503/504 与传输层错误；`redact_urls` 一并抹 userinfo；`elapsed` 越界时丢弃该值。

- [ ] **P2-13 外部工具的诊断信息与输入容错**
  - 现状：① Whisper-Server 的 stdout/stderr 均 `Stdio::null()` (src/whisper.rs:189-191)，启动失败只报退出码；② 900 秒转写预算是整次上传 + 转写的硬顶 (src/whisper.rs:25)；③ `probe` 数值解析用 u32，超 4.29 Gbps 的码率显示假值或缺失 (src/probe.rs:495-502)；④ `resolve_user_path` 对目录返回 None，与 `resolve_env_candidate` 会在目录里找 exe 的行为相反 (src/tools.rs:127-129 vs 160-167)。
  - 做法：stderr 接管道留尾部几行 (同 convert 的 STDERR_TAIL)；转写预算与时长挂钩；bit_rate 用 u64；手动路径框也认目录。

- [ ] **P2-14 配置字段零校验，原子写不刷盘**
  - 现状：端口 0、无 scheme 的 `base_url`、越界的 `temperature` 都能写进配置并静默生效 (src/config.rs:27、80-83)；`fs::write` 后直接 `rename`，没有 `sync_all` (src/config.rs:229-236)。
  - 风险：手改 config.json 后表现为「莫名其妙的网络错误」；保存后立刻掉电可能留下空 config.json，再叠加 P1-5 就是丢配置。
  - 做法：加载时校验并把非法值退回默认、记进 `load_warnings`；写用 `File::sync_all` 后 rename。

- [ ] **P2-15 单实例与启动失败出口**
  - 现状：pid 文件只写不删 (src/platform.rs:145-163)，pid 缺失时退回按标题查找，而标题对不同 `--config-dir` 是相同的 (src/platform.rs:196-206)；`main.rs:123` 用 `expect("打开窗口失败")`，日志初始化失败时 `SINK` 未设，panic 信息无处可写 (src/logger.rs:38-40)。
  - 风险：多开不同配置目录时激活错窗口；崩溃兜底在最需要排障的场景失效，用户只看到程序消失。
  - 做法：pid 缺失时不退回标题查找，退出时删 `instance.pid`；日志初始化失败退化为 MessageBox 或写 %TEMP%，主启动失败用对话框报错而非 panic。

- [ ] **P2-16 构建脚本的三处小坑**
  - 现状：`build.ps1` 的 PE 自检对图标只验证资源目录非空就输出「图标资源已在」，`$PeOffset` 越界时抛原始 .NET 异常 (utils/build.ps1:73-93)；版本「末位 0 省略」口径不一致：`check.ps1` 的 `-replace '(\.0)+$',''` 会把 1.0.0 算成 `1`，`platform.rs:373` 只 `strip_suffix(".0")` 一次得 `1.0`。
  - 风险：图标丢失但 manifest 在时自检假阳性；未来 bump 到 x.0.0 时本地门禁误报版本不一致。
  - 做法：按资源类型查 `RT_GROUP_ICON` 并先校验偏移落在文件长度内；`check.ps1` 复刻 `strip_suffix(".0")` 语义。

- [ ] **P2-17 失败分支测试几乎为零**
  - 现状：假 ffprobe / 假 ffmpeg 只演「回固定输出并 exit 0」的成功路径 (src/convert.rs:1242-1274)；`redownload` (约 200 行、最复杂的状态机)、`fetch_stream` 的取消路径、`subtitles_filter` 的转义 (只有一条 `C:\videos\a.mkv`，没有空格 / 中文 / `[` / `=`) 都没有单测。
  - 风险：拼接、删除、转义这些最容易回归的边角改坏不会被发现。
  - 做法：用 `.cmd` 假 ffmpeg 补「退出码非零、输出垃圾、写 0 字节输出、被 kill」四类用例；`redownload` 照 `a_fake_ffmpeg_merges_streams…` 的路子补一套假服务用例。

- [ ] **P2-18 注释错位与跨页耦合**
  - 现状：`logger.rs:6` 的「托盘是进程级的全局单例」疑为「落盘」笔误，`logger.rs:26-27` 描述的是 `init` 却挂在 `log_file` 上；`main.rs:103` 行尾注释挂在 `apply_mica` 行，实际描述的是下一行；`pages/convert.rs:1472` 的「改一行共享状态」错挂在 `output_ready` 上；`pages/settings.rs:540-541` 两行互相矛盾；设置页直接读写 `self.convert.output` 的文本与禁用态，靠字符串比较维持一致 (src/pages/settings.rs:629-643)。
  - 做法：注释移回对应函数；把「输出目录」的归属权收回外壳或转换页，暴露窄接口。

---

## 不做 / 已否决

- **不用 yt-dlp 子进程抓抖音**：上游 Douyin 提取器在 web detail JSON 处返回空，`Fresh cookies` 是误导性报错；保留 `_ROUTER_DATA` 分享页兜底，理由见 [docs/internals.md](docs/internals.md)。
- **不装 pre-push hook**：只提供 `utils/check.ps1`，手动执行。
- **暂不恢复 GitHub Actions**：私有仓库会消耗额度；等公开后再评估。
- **不设 `panic = "abort"`**：现有 `catch_unwind` 依赖 unwind；除非先移除它。
- **下载队列保持单任务**：产品设计，不改成并发。

## 建议顺序

1. P0-1 + P0-2：先把「终止 / 失败后记录与磁盘一致」立起来，这两条是全项目唯一会真丢产物的地方。
2. P0-3 + P0-4 + P1-7：转换页 ffmpeg 的超时、看门狗、退出收尾与 `.part` 改名，一起做才有意义。
3. P1-3 ~ P1-6：脱敏下沉与配置 / 记录的写回边界。
4. P1-1 + P1-2：并发放行与下载成功判据。
5. P2 按实际痛点穿插；P2-3、P2-5 顺手做掉成本很低。
