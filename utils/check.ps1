# 本地门禁脚本：格式检查、Clippy 与测试三件套，逐项打印并用退出码汇总。
#
# 用法 (在项目根目录)：
#   pwsh -NoProfile -File .\utils\check.ps1
#
# 不装 pre-push hook：提交前手动跑一次。三项都会跑完再汇总，
# 一项失败也继续下一项，方便一次看清全部问题。

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)

$ScriptRoot = $PSScriptRoot
if ([string]::IsNullOrEmpty($ScriptRoot)) { $ScriptRoot = (Get-Location).ProviderPath }
$ProjectRoot = Split-Path -Parent $ScriptRoot
Set-Location -LiteralPath $ProjectRoot
try { $Host.UI.RawUI.WindowTitle = '视频工具箱 - 本地检查' } catch { }

if (-not (Test-Path -LiteralPath 'Cargo.toml')) {
    Write-Host "当前目录不像是一个 Rust 项目 (找不到 Cargo.toml)：$ProjectRoot"
    exit 1
}

# cargo 必须在 Path 上：缺了就给一句人话，别抛「术语不被识别」的裸异常。
$Cargo = @(
    Get-Command -Name 'cargo' -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
)
if ($Cargo.Count -eq 0) {
    Write-Host '没有找到 cargo 这个外部程序 (请安装 Rust 工具链或把它的 bin 目录加进 Path)！'
    exit 1
}

$Failed = $false

Write-Host ''
Write-Host '==> 1/3 格式检查 (cargo fmt --all -- --check)'
& cargo fmt --all -- --check
if ($LASTEXITCODE -ne 0) {
    Write-Host "格式检查未通过 (退出码 $LASTEXITCODE)。可先运行 cargo fmt --all 自动格式化。"
    $Failed = $true
}

Write-Host ''
Write-Host '==> 2/3 Clippy (cargo clippy --all-targets -- -D warnings)'
& cargo clippy --all-targets -- -D warnings
if ($LASTEXITCODE -ne 0) {
    Write-Host "Clippy 未通过 (退出码 $LASTEXITCODE)。"
    $Failed = $true
}

Write-Host ''
Write-Host '==> 3/3 测试 (cargo test)'
& cargo test
if ($LASTEXITCODE -ne 0) {
    Write-Host "测试未通过 (退出码 $LASTEXITCODE)。"
    $Failed = $true
}

Write-Host ''
if ($Failed) {
    Write-Host '本地检查未通过，请按上面的提示逐项修复。'
    exit 1
}
Write-Host '本地检查全部通过。'
exit 0
