# video-toolbox

视频工具箱：把视频文件拖进窗口，读取容器类型、视频流编码、分辨率与色深、音频流编码、采样率与码率，并可把一行信息复制成 `1080p HEVC-10bit AAC` 形式的信息标签。

> 当前版本：**v0.1** (版本号以 `Cargo.toml` 为准)

## 部署流程

### 依赖说明

| 程序 | 版本 | 说明 |
| --- | :-: | --- |
| Rust | ≥1.85 | 使用 `edition 2024` |
| gpui-kit | 0.7.3 | 唯一直接 GUI 依赖，带出 gpui / gpui-base / gpui-component / assets |
| gpui-kit-skeuomorph | 0.1.3 | 拟物样式与组件库，`Cargo.toml` 按 rev 锁定远端最新提交 |
| FFmpeg | ≥4.2 | 提供 `ffprobe`，优先使用；也可在设置界面手动指定 |
| MediaInfo | ≥24.01 | 兜底分析工具；也可在设置界面手动指定 |

### 具体步骤

```bash
# 1. 编译 (首次会拉取 Cargo.toml 里锁定的组件库提交)
cargo build
# 2. 运行
cargo run
```

组件库按 `rev` 锁定在 `Cargo.toml`；改库时先提交库，再把这里的 `rev` 更新到新提交。

首次编译要构建 wgpu 全家桶，耗时较长且没有输出，不是卡死；之后只改自身代码是秒级。

调试构建同样是 Windows 窗口子系统：双击与 `cargo run` 都不带控制台，代价是 `println!` 没有输出。程序内调用 `ffprobe` / `mediainfo` 时一律带 `CREATE_NO_WINDOW`，不会闪黑窗口。

## 使用说明

### 窗口与主题

- 启动窗口 1024 × 640，最小 600 × 400，启动时水平垂直居中；
- 启动时读取系统浅 / 深色并跟随；顶栏右侧「浅色 | 深色」可手动切换，手动选过之后本次运行不再跟随系统；
- 启动时读取系统主题色并写成 primary 颜色；表格 / 列表的选中底色与右击聚焦边框也从它推导 (底色 20%、边框 30%)；
- 顶栏下边与状态栏上边各有一条 1px 分隔线；
- 顶栏与状态栏透出 Windows 11 的 Mica 系统材质 (build 22621 起)，内容区保持不透明；系统不支持时整窗退回不透明底色。

### 信息界面

1. 把视频文件直接拖到表格区域，仅识别视频文件 (按扩展名判定)；
2. 每个文件在后台调用 `ffprobe`，失败或缺失时回退 `mediainfo`；
3. 表格显示文件名、容器类型、视频流编码、分辨率与色深、音频流编码、采样率与码率，高度跟随窗口剩余空间；点击表头右侧的排序图标可以在降序 / 升序 / 原始顺序之间切换；拖动表头分隔线可以调整列宽，刷新后保持；
4. 在表格条目上右击可以「复制信息标签」或「删除条目」。信息标签形如 `1080p HEVC-10bit AAC`，多条音轨用 ` + ` 连接，没有视频轨时是 `N/A N/A AAC`。菜单项不带图标，「删除条目」用主题的语义色 (danger) 标出；
5. 表格下方左侧是「全部复制」与「清空列表」，右侧是「撤销操作」：前者把当前各条信息标签去重后逐行写入剪贴板，清空移除全部结果，撤销可以回退一次删除条目或一次清空。

「采样率与码率」取第一条音轨的采样率与音频码率，例如 `48 kHz · 640 kb/s`。

码率先取 ffprobe 的 `bit_rate`，其次取 Matroska 的 `BPS` 标签，最后用 mediainfo 补缺；容器头里根本没有记录码率时 (例如 ffmpeg 封装的 MKV)，这一栏只显示采样率。

### 设置界面

- 外部工具优先从环境变量读取，其次按 PATH 搜索；
- 左侧导航顶部是 `text_base()` 的「设置导航」标题，底色浅色取主题灰、深色固定 `#232323`；当前项只靠字重与中性前景色区分，不染系统主题色、也不铺背景；
- 路径输入框直接用 `gpui-kit-skeuomorph` 的 `DoubleBorderInput` 组件，输入状态由组件持有；「浏览」「自动」不带图标、整体靠右，输入框自动延伸占满剩余宽度；
- 「浏览」手动选择可执行文件，「自动」重新按环境变量 / PATH 检测；
- 手动指定的路径会写入配置文件，字段为 `null` 表示重新跟随自动检测。

#### 配置文件目录

默认 `%APPDATA%\video-toolbox\config.json`。启动参数 `--config-dir <目录>` 可以把这一次运行的配置换到别处，调试与截图核对时用它避免污染真实配置：

```bash
cargo run -- --config-dir D:\temp\video-toolbox
```

### 环境变量

| 变量 | 说明 |
| --- | --- |
| `FFPROBE` / `FFPROBE_PATH` | ffprobe 可执行文件本身或它所在的目录 |
| `MEDIAINFO` / `MEDIAINFO_PATH` | mediainfo 可执行文件本身或它所在的目录 |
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

## 更新说明

### v0.1

- 顶栏渐变描边按钮组切换「信息 / 下载 / 转换 / 设置」，右侧按钮组指示并切换浅色 / 深色；
- 顶栏下边、状态栏上边各有一条 1px 分隔线；
- 信息界面：直接在表格上拖放分析、列排序与列宽调整、条目右键菜单 (复制信息标签 / 删除条目，无图标，删除项用语义色)，以及表格下方的「全部复制」「清空列表」「撤销操作」；
- 设置界面：左侧带「设置导航」标题的灰色导航 (深色 `#232323`) 与「外部工具」区块，FFprobe / MediaInfo 路径直接使用 `DoubleBorderInput` 组件，「浏览」「自动」无图标并靠右对齐，路径写入配置文件；
- 启动跟随系统深浅色与主题色，顶栏与状态栏挂 Windows 11 Mica 材质；
- 表格选中底色与右击聚焦边框跟随系统主题色；设置导航当前项用中性色，不染主题色、也不铺背景；
- 调试与发布构建都不带控制台，调用外部命令不闪黑窗口；
- 下载与转换界面暂时留空。
