# 编译脚本：cargo build --release，把可执行文件归拢到 dist\，最后自检 PE 头。
#
# 用法 (在项目根目录)：
#   pwsh -NoProfile -File .\utils\build.ps1
#
# 产物统一放 dist\ 而不是直接用 target\release\：drop.ps1 需要一个稳定的定位点，
# 项目名也从 dist 里的 exe 反推 (只有 exe 名才是要装的东西)。
# 跑完即退、不等待按键 (可能被 install.ps1 串联调用，等待只会挡住无人值守)。

$ErrorActionPreference = 'Stop'
# 子进程 (cargo 与它调用的 rc.exe) 的输出按 UTF-8 不按控制台代码页 (本机 GBK) 解，
# 否则日志里的中文乱码。
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)

$ScriptRoot = $PSScriptRoot
if ([string]::IsNullOrEmpty($ScriptRoot)) { $ScriptRoot = (Get-Location).ProviderPath }
$ProjectRoot = Split-Path -Parent $ScriptRoot
Set-Location -LiteralPath $ProjectRoot
try { $Host.UI.RawUI.WindowTitle = '视频工具箱 - 编译' } catch { }

if (-not (Test-Path -LiteralPath 'Cargo.toml')) {
    Write-Host "当前目录不像是一个 Rust 项目 (找不到 Cargo.toml) ：$ProjectRoot"
    exit 1
}

# cargo 必须在 Path 上：缺了就给一句人话，别抛「术语不被识别」的裸异常
# (与 drop.ps1 对 7za.exe / Gen-InstallScript3.exe 的口径一致)。
$Cargo = @(
    Get-Command -Name 'cargo' -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
)
if ($Cargo.Count -eq 0) {
    Write-Host '没有找到 cargo 这个外部程序 (请安装 Rust 工具链或把它的 bin 目录加进 Path) ！'
    exit 1
}

Write-Host '正在编译 (cargo build --release) . . .'
& cargo build --release
if ($LASTEXITCODE -ne 0) {
    Write-Host "编译失败！cargo 的退出码为 $LASTEXITCODE"
    exit 1
}

# exe 名从 Cargo.toml 反推 (单一来源)：有 [[bin]] 段就用它的 name，否则用包名。
# 只复制这一个文件、不用 *.exe 通配 —— bin 改名后 cargo 不会删掉旧产物，
# 两个 exe 一起进 dist 会让 drop.ps1 推出错误的项目名 (安装目录与快捷方式都会跟着错)。
$CargoToml = Get-Content -LiteralPath 'Cargo.toml' -Raw -Encoding UTF8
if ($CargoToml -match '(?ms)^\[\[bin\]\].*?^\s*name\s*=\s*"([^"]+)"') {
    $ExeName = $Matches[1]
} elseif ($CargoToml -match '(?ms)^\[package\].*?^\s*name\s*=\s*"([^"]+)"') {
    $ExeName = $Matches[1]
} else {
    Write-Host '没能从 Cargo.toml 读到可执行文件名 (既没有 [[bin]] 段，也没有 [package] 的 name) ！'
    exit 1
}

$Exe = Join-Path 'target\release' "$ExeName.exe"
if (-not (Test-Path -LiteralPath $Exe)) {
    Write-Host "编译成功，但找不到产物：$(Join-Path $ProjectRoot $Exe)"
    exit 1
}

if (Test-Path -LiteralPath 'dist') { Remove-Item -LiteralPath 'dist' -Recurse -Force }
$null = New-Item -ItemType Directory -Path 'dist'
Copy-Item -LiteralPath $Exe -Destination (Join-Path 'dist' "$ExeName.exe")

# PE 头自检：GUI 子系统与图标资源，这两样都属于「丢了也不报错」的东西 ——
# Subsystem 是 3 (控制台) 时双击会多弹一个黑窗口，icon.ico 没被 rc.exe 编进去时
# 标题栏与任务栏是空白的 Windows 默认图标，两种都能编译通过、直到肉眼看出来才发现。
$ExePath = Join-Path $ProjectRoot "dist\$ExeName.exe"
$Bytes = [System.IO.File]::ReadAllBytes($ExePath)
$PeOffset = [System.BitConverter]::ToInt32($Bytes, 0x3C)
if ([System.BitConverter]::ToUInt32($Bytes, $PeOffset) -ne 0x00004550) {
    Write-Host "PE 头自检失败：$ExePath 不是有效的 PE 文件"
    exit 1
}
# PE32+ 的偏移固定：Subsystem 在可选头 +68，资源目录 RVA 在数据目录第 3 项 (+128)。
$Subsystem = [System.BitConverter]::ToUInt16($Bytes, $PeOffset + 92)
$ResourceRva = [System.BitConverter]::ToUInt32($Bytes, $PeOffset + 152)
if ($Subsystem -ne 2) {
    Write-Host "PE 头自检失败：Subsystem = $Subsystem (Release 应为 2 = GUI)；为 3 说明按控制台子系统链接，双击时会多弹一个黑窗口，检查 src\main.rs 顶部的 windows_subsystem 属性。"
    exit 1
}
if ($ResourceRva -eq 0) {
    Write-Host 'PE 头自检失败：exe 里没有资源目录，图标没编进去 (见 build.rs 与 icon.ico，资源编译需要 MSVC 工具链的 rc.exe) 。'
    exit 1
}

Write-Host ''
Write-Host "编译完成！产物已归拢到：$(Join-Path $ProjectRoot 'dist')"
Get-ChildItem -LiteralPath 'dist' | ForEach-Object { Write-Host "  $($_.Name)" }
Write-Host "自检通过：Subsystem = 2 (GUI)，图标资源已在 (资源目录 RVA = 0x$($ResourceRva.ToString('x')))"
exit 0
