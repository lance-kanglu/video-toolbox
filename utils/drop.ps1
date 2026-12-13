# 打包脚本：把 dist\ 压成 Setup.7z，用 Gen-InstallScript3 生成 Setup.ps1 + Setup.cmd，
# 三件一起放到桌面 <项目名>\ 文件夹。
#
# 用法 (在项目根目录)：
#   pwsh -NoProfile -File .\utils\drop.ps1
#
# 三个脚本之所以用 .ps1 而不是 .cmd：桌面快捷方式名是中文 (视频工具箱)，
# .cmd 的参数要过系统 ANSI 代码页，中文会被破坏；gen3 的产物本身也是
# Setup.ps1 + Setup.cmd 两件套，走 PowerShell 一路都是 UTF-16 / UTF-8。
# 跑完即退、不等待按键 (可能被 install.ps1 串联调用)。

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$OutputEncoding = [System.Text.UTF8Encoding]::new($false)

$ScriptRoot = $PSScriptRoot
if ([string]::IsNullOrEmpty($ScriptRoot)) { $ScriptRoot = (Get-Location).ProviderPath }
$ProjectRoot = Split-Path -Parent $ScriptRoot
Set-Location -LiteralPath $ProjectRoot
try { $Host.UI.RawUI.WindowTitle = '视频工具箱 - 打包' } catch { }

$DistDir = Join-Path $ProjectRoot 'dist'
if (-not (Test-Path -LiteralPath $DistDir)) {
    Write-Host "还没有 dist 目录，请先运行 utils\build.ps1 ：$DistDir"
    exit 1
}

# 项目名从编译产物反推：exe 名就是安装目录名与桌面文件夹名。dist 里只该有一个程序 exe
# —— 多个的话项目名取谁都不对，与其猜一个不如直接停下让人清干净 (build.ps1 每次都
# 重建 dist，正常不会出现)。NSIS 生成的 *-Setup.exe 不算程序本体。
$ExeFiles = @(Get-ChildItem -LiteralPath $DistDir -Filter '*.exe' -File |
    Where-Object { $_.Name -notlike '*-Setup.exe' })
if ($ExeFiles.Count -eq 0) {
    Write-Host "dist 里没有 exe，请先运行 utils\build.ps1 ：$DistDir"
    exit 1
}
if ($ExeFiles.Count -ne 1) {
    Write-Host "dist 里有 $($ExeFiles.Count) 个 exe，项目名无法确定。清掉 dist 后重跑 utils\build.ps1："
    $ExeFiles | ForEach-Object { Write-Host "  $($_.Name)" }
    exit 1
}
$ProjectName = [System.IO.Path]::GetFileNameWithoutExtension($ExeFiles[0].Name)

# 快捷方式显示名与 exe 名解耦：桌面上那条快捷方式叫「视频工具箱」。
# 它是中文，正是这套脚本必须走 .ps1 的原因 (见文件头)。
$ShortcutName = '视频工具箱'
$ShortcutTarget = "$ProjectName\$ProjectName.exe"

# 解压 / 压缩程序：PATH 里的 7za.exe，找不到再退到注册表里的完整版 7-Zip 的 7z.exe
# (与 Gen-InstallScript3 自己解析解压程序的顺序一致)。
$SevenZip = ''
foreach ($name in @('7za.exe', '7za')) {
    $found = @(Get-Command -Name $name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1)
    if ($found.Count -gt 0) { $SevenZip = $found[0].Source; break }
}
if ([string]::IsNullOrEmpty($SevenZip)) {
    foreach ($key in 'HKCU:\Software\7-Zip', 'HKLM:\SOFTWARE\7-Zip', 'HKLM:\SOFTWARE\WOW6432Node\7-Zip') {
        $dir = (Get-ItemProperty -Path $key -Name Path -ErrorAction SilentlyContinue).Path
        if ([string]::IsNullOrEmpty($dir)) { continue }
        $candidate = Join-Path $dir '7z.exe'
        if (Test-Path -LiteralPath $candidate) { $SevenZip = $candidate; break }
    }
}
if ([string]::IsNullOrEmpty($SevenZip)) {
    Write-Host '没有找到 7za.exe 这个外部程序，注册表里也没有完整版 7-Zip 的 7z.exe ！'
    exit 1
}

# 安装脚本生成工具：走 PATH，不硬编码机器相关的路径。这里与 gen_install_script_3
# 自己的 utils\drop 不同 —— 那个项目用 ..\target\release\<项目名>.exe 自举
# (它就是生成器本身)，本项目只是消费方，必须从 PATH 取工具。
$GenInstall = @(Get-Command -Name 'Gen-InstallScript3.exe' -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1)
if ($GenInstall.Count -eq 0) {
    Write-Host '没有找到 Gen-InstallScript3.exe 这个外部程序 (请安装它或把它所在目录加进 Path) ！'
    exit 1
}
$GenInstallPath = $GenInstall[0].Source

# 桌面 <项目名>\ 文件夹。下一步会把它整个删掉重建，所以先把待删路径钉死在桌面之内，
# 并且确认它就是上面算出来的那一个 —— 万一项目名异常，宁可停下也不能删错东西。
$DesktopDir = [Environment]::GetFolderPath('Desktop')
if ([string]::IsNullOrEmpty($DesktopDir)) { $DesktopDir = Join-Path $env:USERPROFILE 'Desktop' }
$TargetDir = Join-Path $DesktopDir $ProjectName
if (-not $TargetDir.StartsWith($DesktopDir, [StringComparison]::OrdinalIgnoreCase)) {
    Write-Host "拒绝操作桌面之外的路径：$TargetDir"
    exit 1
}

# 上一轮失败可能把 Setup 产物留在 dist 里：压进新包会让「三件产物」守卫拿旧产物
# 蒙混过关，旧的 Setup.7z 还会被 7za 当成待更新的归档接着改。NSIS 的安装包同理，
# 它比程序 exe 大，混进压缩包还会把安装包套进安装包。打包前都清掉。
Get-ChildItem -LiteralPath $DistDir -File -ErrorAction SilentlyContinue |
    Where-Object { $_.Name -like 'Setup.*' -or $_.Name -like '*-Setup.exe' } |
    Remove-Item -Force

Push-Location -LiteralPath $DistDir
try {
    Write-Host '正在压缩 Setup.7z . . .'
    & $SevenZip a -t7z -mx5 'Setup.7z' '*'
    if ($LASTEXITCODE -ne 0) {
        throw "压缩失败！$SevenZip 的退出码为 $LASTEXITCODE"
    }

    Write-Host '正在生成 Setup.ps1 与 Setup.cmd . . .'
    # programs-notop：dist 内容是散文件 (只有一个 exe)，没有单一顶层文件夹；
    # -st 以 -pf 开头，工具会剥掉前缀再与安装目录拼接；-sn 就是桌面快捷方式名。
    # 纯 GUI 工具不加 -psd (不需要把安装目录塞进用户 Path)。
    & $GenInstallPath programs-notop -zf '.\Setup.7z' -uzp '*' -pf $ProjectName -st $ShortcutTarget -sn $ShortcutName
    if ($LASTEXITCODE -ne 0) {
        throw "生成安装脚本失败！Gen-InstallScript3 的退出码为 $LASTEXITCODE"
    }

    # 生成器的产物是三件：少一件就得到半套 (只移 Setup.ps1 双击没反应，
    # 只移 Setup.cmd 启动层找不到本体)，所以搬之前先逐件确认存在。
    foreach ($name in 'Setup.7z', 'Setup.ps1', 'Setup.cmd') {
        if (-not (Test-Path -LiteralPath $name)) { throw "缺少产物：$name" }
    }

    if (Test-Path -LiteralPath $TargetDir) { Remove-Item -LiteralPath $TargetDir -Recurse -Force }
    $null = New-Item -ItemType Directory -Path $TargetDir
    Move-Item -LiteralPath 'Setup.7z' -Destination $TargetDir
    Move-Item -LiteralPath 'Setup.ps1' -Destination $TargetDir
    Move-Item -LiteralPath 'Setup.cmd' -Destination $TargetDir
} catch {
    Write-Host $_.Exception.Message
    Pop-Location
    exit 1
}
Pop-Location

Write-Host ''
Write-Host "打包完成！产物在：$TargetDir"
Write-Host '  Setup.7z   压缩包'
Write-Host '  Setup.ps1  安装脚本本体'
Write-Host '  Setup.cmd  启动层 (双击它开始安装)'
Start-Process -FilePath $TargetDir
exit 0
