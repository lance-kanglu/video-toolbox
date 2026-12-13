# NSIS 安装包生成脚本：校验 dist 与版本号、生成许可页 RTF、按需重做图标、
# 调 makensis 出安装包。
#
# 用法 (在项目根目录)：
#   pwsh -NoProfile -File .\utils\build.ps1   # 先产出 dist (含 exe 与 LICENSE)
#   pwsh -NoProfile -File .\nsis\build.ps1
#
# 产物：dist\video-toolbox-<版本>-Setup.exe。脚本跑完即退, 不等待按键。

param(
    # icon.ico 改过但时间戳没变 (或想强制重画) 时用它
    [switch]$RefreshIcons
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)

$ScriptRoot = $PSScriptRoot
if ([string]::IsNullOrEmpty($ScriptRoot)) { $ScriptRoot = (Get-Location).ProviderPath }
$ProjectRoot = Split-Path -Parent $ScriptRoot
Set-Location -LiteralPath $ProjectRoot
try { $Host.UI.RawUI.WindowTitle = '视频工具箱 - 生成安装包' } catch { }

$NsiScript = Join-Path $ScriptRoot 'installer.nsi'

function Stop-WithMessage {
    param([string]$Message)
    Write-Host $Message
    exit 1
}

# ---------------------------------------------------------------- 从 nsi 读 exe 名

# exe 名只维护在 installer.nsi 里一处：这里反读回来, 免得改名时漏掉半个脚本。
$NsiText = [System.IO.File]::ReadAllText($NsiScript, [System.Text.Encoding]::UTF8)
if ($NsiText -notmatch '!define\s+APP_FILE_NAME\s+"([^"]+)"') {
    Stop-WithMessage "installer.nsi 里找不到 !define APP_FILE_NAME \"...\"。"
}
$AppFileName = $Matches[1]

# ---------------------------------------------------------------- 版本号

$Version = $null
$CargoToml = Join-Path $ProjectRoot 'Cargo.toml'
if (Test-Path -LiteralPath $CargoToml) {
    # 只认 [package] 段里的 version
    $InPackage = $false
    foreach ($line in Get-Content -LiteralPath $CargoToml -Encoding UTF8) {
        if ($line -match '^\s*\[([^\]]+)\]\s*$') {
            $InPackage = ($Matches[1].Trim() -eq 'package')
            continue
        }
        if ($InPackage -and $line -match '^\s*version\s*=\s*"([^"]+)"\s*$') {
            $Version = $Matches[1]
            break
        }
    }
}
if ([string]::IsNullOrEmpty($Version)) {
    Stop-WithMessage '找不到版本号：需要 Cargo.toml 的 [package] version。'
}
if ($Version -notmatch '^(\d+)\.(\d+)\.(\d+)(?:\.(\d+))?') {
    Stop-WithMessage "版本号不适合写进安装包 (需要数字加点)：$Version"
}
$Major = $Matches[1]
$Minor = $Matches[2]
$Patch = $Matches[3]
$Build = if ($Matches[4]) { $Matches[4] } else { '0' }
$Version4 = "$Major.$Minor.$Patch.$Build"

# ---------------------------------------------------------------- 产物校验

$DistDir = Join-Path $ProjectRoot 'dist'
$ExePath = Join-Path $DistDir "$AppFileName.exe"
if (-not (Test-Path -LiteralPath $ExePath)) {
    Stop-WithMessage "还没有 dist\$AppFileName.exe，请先运行：pwsh -NoProfile -File .\utils\build.ps1"
}
if (-not (Test-Path -LiteralPath (Join-Path $DistDir 'LICENSE'))) {
    Stop-WithMessage 'dist 里缺少 LICENSE，请先用 utils\build.ps1 重新生成 dist (安装包要随附许可文件)。'
}

# 有版本资源就核对前三段, 没有就跳过。
# exe 写成四段 (1.7.0.0) 与版本源三段 (1.7.0) 视为一致。
$ProductVersion = (Get-Item -LiteralPath $ExePath).VersionInfo.ProductVersion
if (-not [string]::IsNullOrEmpty($ProductVersion)) {
    $ProductCore = ($ProductVersion -split '\.')[0..2] -join '.'
    $VersionCore = ((($Version -split '[-+]')[0]) -split '\.')[0..2] -join '.'
    if ($ProductCore -ne $VersionCore) {
        Stop-WithMessage "dist\$AppFileName.exe 的 ProductVersion = $ProductVersion，版本源是 $Version。请重新构建。"
    }
}

# ---------------------------------------------------------------- 许可页

# NSIS 的许可页按纯文本读文件, UTF-8 无 BOM 的 LICENSE 会按 ANSI 解码导致乱码。
# 这里生成 RTF 转义副本给 makensis, 源文件保持原样; .build 由 .gitignore 排除。
function ConvertTo-LicenseRtf {
    param([string]$Text)

    $builder = [System.Text.StringBuilder]::new()
    [void]$builder.Append('{\rtf1\ansi\ansicpg1252\deff0{\fonttbl{\f0\fnil\fcharset134 Microsoft YaHei;}}\viewkind4\uc1\pard\f0\fs20 ')
    [void]$builder.Append("`r`n")
    foreach ($line in ($Text -split '\r?\n')) {
        $escaped = [System.Text.StringBuilder]::new()
        foreach ($ch in $line.ToCharArray()) {
            switch ($ch) {
                '\' { [void]$escaped.Append('\\') }
                '{' { [void]$escaped.Append('\{') }
                '}' { [void]$escaped.Append('\}') }
                default {
                    $code = [int]$ch
                    if ($code -gt 127) {
                        # RTF 的 \uN 是有符号 16 位整数
                        if ($code -gt 32767) { $code -= 65536 }
                        [void]$escaped.Append("\u${code}?")
                    } else {
                        [void]$escaped.Append($ch)
                    }
                }
            }
        }
        [void]$builder.Append($escaped.ToString()).Append('\par').Append("`r`n")
    }
    [void]$builder.Append('}')
    return $builder.ToString()
}

$BuildDir = Join-Path $ScriptRoot '.build'
$LicenseOut = Join-Path $BuildDir 'license.rtf'
$null = New-Item -ItemType Directory -Path $BuildDir -Force
$LicenseText = [System.IO.File]::ReadAllText((Join-Path $DistDir 'LICENSE'), [System.Text.Encoding]::UTF8)
[System.IO.File]::WriteAllText($LicenseOut, (ConvertTo-LicenseRtf $LicenseText), [System.Text.Encoding]::ASCII)

# ---------------------------------------------------------------- 图标

$IconSource = Join-Path $ProjectRoot 'icon.ico'
$InstallerIcon = Join-Path $ScriptRoot 'icons\installer.ico'
$UninstallerIcon = Join-Path $ScriptRoot 'icons\uninstaller.ico'
$IconGenerator = Join-Path $ScriptRoot 'make-icons.py'

$IconsMissing = (-not (Test-Path -LiteralPath $InstallerIcon)) -or (-not (Test-Path -LiteralPath $UninstallerIcon))
$IconsStale = $false
if (-not $IconsMissing -and (Test-Path -LiteralPath $IconSource)) {
    $SourceTime = (Get-Item -LiteralPath $IconSource).LastWriteTimeUtc
    $IconsStale = ($SourceTime -gt (Get-Item -LiteralPath $InstallerIcon).LastWriteTimeUtc) -or
                  ($SourceTime -gt (Get-Item -LiteralPath $UninstallerIcon).LastWriteTimeUtc)
}

if ($RefreshIcons -or $IconsMissing -or $IconsStale) {
    $Python = @(
        Get-Command -Name 'python' -CommandType Application -ErrorAction SilentlyContinue |
            Select-Object -First 1
    )
    if ($Python.Count -eq 0) {
        Stop-WithMessage '需要重新生成图标, 但 PATH 里没有 python (图标脚本依赖 Pillow)。'
    }
    Write-Host '正在生成安装包图标 . . .'
    & $Python[0].Source $IconGenerator
    if ($LASTEXITCODE -ne 0) {
        Stop-WithMessage "生成图标失败！python 的退出码为 $LASTEXITCODE"
    }
}

# ---------------------------------------------------------------- makensis

$Candidates = @()
$OnPath = @(
    Get-Command -Name 'makensis.exe' -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
)
if ($OnPath.Count -gt 0) { $Candidates += $OnPath[0].Source }

# NSIS 安装时把自己的目录写进注册表默认值 (64 位系统在 WOW6432Node 下)
foreach ($key in 'HKLM:\SOFTWARE\NSIS', 'HKLM:\SOFTWARE\WOW6432Node\NSIS', 'HKCU:\SOFTWARE\NSIS') {
    $dir = (Get-ItemProperty -LiteralPath $key -ErrorAction SilentlyContinue).'(default)'
    if (-not [string]::IsNullOrEmpty($dir)) { $Candidates += (Join-Path $dir 'makensis.exe') }
}
if (-not [string]::IsNullOrEmpty($env:ProgramFiles)) {
    $Candidates += Join-Path $env:ProgramFiles 'NSIS\makensis.exe'
}
$ProgramFilesX86 = ${env:ProgramFiles(x86)}
if (-not [string]::IsNullOrEmpty($ProgramFilesX86)) {
    $Candidates += Join-Path $ProgramFilesX86 'NSIS\makensis.exe'
}
if (-not [string]::IsNullOrEmpty($env:LOCALAPPDATA)) {
    $Candidates += Join-Path $env:LOCALAPPDATA 'Programs\NSIS\makensis.exe'
}

$Makensis = $Candidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if ([string]::IsNullOrEmpty($Makensis)) {
    Stop-WithMessage '没有找到 makensis.exe (NSIS 3)，请安装 NSIS 或把它所在目录加进 Path。'
}

$MakensisVersion = (& $Makensis /VERSION) -join ' '
if ($MakensisVersion -notmatch 'v(\d+)\.') {
    Stop-WithMessage "无法识别 makensis 的版本：$MakensisVersion"
}
if ([int]$Matches[1] -lt 3) {
    Stop-WithMessage "NSIS 版本过低 ($MakensisVersion)，安装脚本需要 NSIS 3 的 Unicode 支持。"
}

# ---------------------------------------------------------------- 编译

Write-Host "正在编译安装包 (NSIS $MakensisVersion，版本 $Version) . . ."
Push-Location -LiteralPath $ScriptRoot
try {
    & $Makensis /V3 "/DAPP_VERSION=$Version" "/DAPP_VERSION4=$Version4" $NsiScript
    $MakensisExit = $LASTEXITCODE
} finally {
    Pop-Location
}
if ($MakensisExit -ne 0) {
    Stop-WithMessage "生成安装包失败！makensis 的退出码为 $MakensisExit"
}

$SetupPath = Join-Path $DistDir "$AppFileName-$Version-Setup.exe"
if (-not (Test-Path -LiteralPath $SetupPath)) {
    Stop-WithMessage "makensis 报告成功，但找不到产物：$SetupPath"
}

$SetupSize = (Get-Item -LiteralPath $SetupPath).Length
$SetupHash = (Get-FileHash -LiteralPath $SetupPath -Algorithm SHA256).Hash

Write-Host ''
Write-Host "安装包已生成：$SetupPath"
Write-Host ("大小：{0:N2} MB" -f ($SetupSize / 1MB))
Write-Host "SHA256：$SetupHash"
exit 0
