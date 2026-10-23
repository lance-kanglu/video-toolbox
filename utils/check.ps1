# 本地门禁脚本：格式检查、Clippy、测试与版本一致性四项，逐项打印并用退出码汇总。
#
# 用法 (在项目根目录)：
#   pwsh -NoProfile -File .\utils\check.ps1
#
# 不装 pre-push hook：提交前手动跑一次。四项都会跑完再汇总，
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
Write-Host '==> 1/4 格式检查 (cargo fmt --all -- --check)'
& cargo fmt --all -- --check
if ($LASTEXITCODE -ne 0) {
    Write-Host "格式检查未通过 (退出码 $LASTEXITCODE)。可先运行 cargo fmt --all 自动格式化。"
    $Failed = $true
}

Write-Host ''
Write-Host '==> 2/4 Clippy (cargo clippy --all-targets -- -D warnings)'
& cargo clippy --all-targets -- -D warnings
if ($LASTEXITCODE -ne 0) {
    Write-Host "Clippy 未通过 (退出码 $LASTEXITCODE)。"
    $Failed = $true
}

Write-Host ''
Write-Host '==> 3/4 测试 (cargo test)'
& cargo test
if ($LASTEXITCODE -ne 0) {
    Write-Host "测试未通过 (退出码 $LASTEXITCODE)。"
    $Failed = $true
}

Write-Host ''
Write-Host '==> 4/4 文档版本 (Cargo.toml 与 README 当前版本)'
$CargoVersion = $null
$VersionMatch = Select-String -LiteralPath 'Cargo.toml' -Pattern '(?m)^version\s*=\s*"([^"]+)"' | Select-Object -First 1
if ($null -ne $VersionMatch) { $CargoVersion = $VersionMatch.Matches[0].Groups[1].Value }
$ReadmeVersion = $null
$ReadmeMatch = Select-String -LiteralPath 'README.md' -Pattern '当前版本：\*\*v([0-9.]+)\*\*' | Select-Object -First 1
if ($null -ne $ReadmeMatch) { $ReadmeVersion = $ReadmeMatch.Matches[0].Groups[1].Value }
if ([string]::IsNullOrEmpty($CargoVersion) -or [string]::IsNullOrEmpty($ReadmeVersion)) {
    Write-Host '没能从 Cargo.toml 或 README.md 读到版本号。'
    $Failed = $true
} else {
    # README 与 tag 一样只省略最后一位的 0 (1.0.0 → 1.0)，与 platform.rs 的 display_version 一致。
    $DisplayVersion = $CargoVersion -replace '\.0$', ''
    if ($DisplayVersion -ne $ReadmeVersion) {
        Write-Host "版本不一致：Cargo.toml = $CargoVersion (README 应写 v$DisplayVersion)，README = v$ReadmeVersion。"
        $Failed = $true
    } else {
        Write-Host "版本一致：v$DisplayVersion"
    }
}

Write-Host ''
if ($Failed) {
    Write-Host '本地检查未通过，请按上面的提示逐项修复。'
    exit 1
}
Write-Host '本地检查全部通过。'
exit 0
