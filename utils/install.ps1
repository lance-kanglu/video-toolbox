# 一键打包安装脚本：build → drop → 新窗口启动桌面上的 Setup.cmd。
#
# 用法 (在项目根目录)：
#   pwsh -NoProfile -File .\utils\install.ps1
#
# 注意：最后一步是**真正安装**——会把程序装到 %LocalAppData%\Programs\video-toolbox\，
# 并创建桌面快捷方式「视频工具箱」。
#
# 两个子脚本各自开一个进程跑 (与 .cmd 母版里的 CALL 等价)：它们都以 exit 收尾，
# 同进程调用会把本脚本一起结束；分开跑也顺便能靠 -ExecutionPolicy Bypass
# 只放行这两个进程，不受本机执行策略影响。
#
# 子脚本的宿主**故意锁在 Windows PowerShell 5.1 (powershell.exe)**，别顺手改成
# pwsh：三份脚本都存成 UTF-8 带 BOM、按「两边都能跑」维护 —— 5.1 只按 BOM 认
# UTF-8 (没 BOM 就按系统 ANSI 解码，中文提示会乱码)，所以子脚本里也不许用 PS7
# 专有语法，否则走这条路时会静默炸。人手单跑 build.ps1 / drop.ps1 仍可用 `pwsh -File`，
# 带 BOM 的 UTF-8 两边都认。

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)

$ScriptRoot = $PSScriptRoot
if ([string]::IsNullOrEmpty($ScriptRoot)) { $ScriptRoot = (Get-Location).ProviderPath }
$ProjectRoot = Split-Path -Parent $ScriptRoot
Set-Location -LiteralPath $ProjectRoot
try { $Host.UI.RawUI.WindowTitle = '视频工具箱 - 打包并安装' } catch { }

Write-Host '正在执行 build.ps1 . . .'
& powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $ScriptRoot 'build.ps1')
if ($LASTEXITCODE -ne 0) {
    Write-Host "build.ps1 失败 (退出码 $LASTEXITCODE)，已中止。"
    exit 1
}

Write-Host ''
Write-Host '正在执行 drop.ps1 . . .'
& powershell.exe -NoProfile -ExecutionPolicy Bypass -File (Join-Path $ScriptRoot 'drop.ps1')
if ($LASTEXITCODE -ne 0) {
    Write-Host "drop.ps1 失败 (退出码 $LASTEXITCODE)，已中止。"
    exit 1
}

# 项目名自己反推一次，不依赖 drop.ps1 留在同一会话里的变量。判据与 drop.ps1 一致：
# dist 里只该有一个 exe，拿错名字会指错桌面文件夹。
$ExeFiles = @(Get-ChildItem -LiteralPath (Join-Path $ProjectRoot 'dist') -Filter '*.exe' -File)
if ($ExeFiles.Count -ne 1) {
    Write-Host "dist 里有 $($ExeFiles.Count) 个 exe，无法确定项目名，已中止。"
    exit 1
}
$ProjectName = [System.IO.Path]::GetFileNameWithoutExtension($ExeFiles[0].Name)

$DesktopDir = [Environment]::GetFolderPath('Desktop')
if ([string]::IsNullOrEmpty($DesktopDir)) { $DesktopDir = Join-Path $env:USERPROFILE 'Desktop' }
$SetupCmd = Join-Path (Join-Path $DesktopDir $ProjectName) 'Setup.cmd'
if (-not (Test-Path -LiteralPath $SetupCmd)) {
    Write-Host "没有找到安装脚本：$SetupCmd"
    exit 1
}

Write-Host ''
Write-Host "正在新窗口启动 $SetupCmd . . ."
Start-Process -FilePath $SetupCmd -WorkingDirectory (Split-Path -Parent $SetupCmd)
Write-Host '完成！安装脚本已经在新的窗口里跑起来了，按它的提示操作即可。'
exit 0
