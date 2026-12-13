; 视频工具箱的 NSIS 安装/卸载脚本。
;
; 用法:
;   1. 按项目改下面的「参数」块。
;   2. 由 nsis\build.ps1 传 /DAPP_VERSION 与 /DAPP_VERSION4 编译。
;
; 默认是当前用户安装 (装进 %LOCALAPPDATA%\Programs\video-toolbox), 不请求管理员权限;
; 卸载信息写在 HKCU 的 Uninstall 键下, 控制面板的「程序和功能」同样能看到。
; 全机器安装的改法见 windows-nsis-installer 技能的 references\nsis-script-walkthrough.md。

Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
SetCompressorDictSize 64
RequestExecutionLevel user
CRCCheck on

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"

; ---------------------------------------------------------------- 参数 (按项目修改)

!define APP_NAME "视频工具箱"
!define APP_FILE_NAME "video-toolbox"
!define APP_KEY "video-toolbox"
; 数据目录名: %APPDATA%\video-toolbox (与程序源码里的默认配置目录一致)
!define APP_DATA_DIR "video-toolbox"
!define APP_PUBLISHER "lance-kanglu"
!define APP_COPYRIGHT "Copyright (c) 2026 lance-kanglu"

!define APP_EXE "${APP_FILE_NAME}.exe"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_KEY}"
!define CONFIG_DIR "$APPDATA\${APP_DATA_DIR}"

; 路径全部以脚本文件为基准解析, 不依赖 makensis 的当前工作目录
!define SCRIPT_DIR "${__FILEDIR__}"
!define DIST_DIR "${SCRIPT_DIR}\..\dist"
!define ICON_DIR "${SCRIPT_DIR}\icons"
!define LICENSE_FILE "${SCRIPT_DIR}\.build\license.rtf"

!ifndef APP_VERSION
  !error "缺少 APP_VERSION 定义, 请用 nsis\build.ps1 编译。"
!endif
!ifndef APP_VERSION4
  !error "缺少 APP_VERSION4 定义, 请用 nsis\build.ps1 编译。"
!endif

; ---------------------------------------------------------------- 安装包信息

Name "${APP_NAME}"
OutFile "${DIST_DIR}\${APP_FILE_NAME}-${APP_VERSION}-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\${APP_FILE_NAME}"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"
BrandingText "${APP_NAME} ${APP_VERSION} 安装程序"

VIProductVersion "${APP_VERSION4}"
VIAddVersionKey "ProductName" "${APP_NAME}"
VIAddVersionKey "FileDescription" "${APP_NAME} 安装程序"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
VIAddVersionKey "ProductVersion" "${APP_VERSION}"
VIAddVersionKey "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey "LegalCopyright" "${APP_COPYRIGHT}"
VIAddVersionKey "OriginalFilename" "${APP_FILE_NAME}-${APP_VERSION}-Setup.exe"
VIAddVersionKey "InternalName" "${APP_FILE_NAME}"

; ---------------------------------------------------------------- 界面

!define MUI_ICON "${ICON_DIR}\installer.ico"
!define MUI_UNICON "${ICON_DIR}\uninstaller.ico"
!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TITLE "欢迎安装${APP_NAME}"
!define MUI_WELCOMEPAGE_TEXT "这个向导将安装${APP_NAME} ${APP_VERSION}。$\r$\n$\r$\n程序会装进当前用户目录，不需要管理员权限。开始菜单快捷方式一定会创建，桌面快捷方式可以在后面的步骤选择。"
!define MUI_LICENSEPAGE_TEXT_TOP "请阅读下面的许可协议。继续安装表示你接受这些条款。"
!define MUI_COMPONENTSPAGE_SMALLDESC
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP_EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "运行${APP_NAME}"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${LICENSE_FILE}"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

; ---------------------------------------------------------------- 辅助函数

Function RefreshShell
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
FunctionEnd

; 覆盖安装前先卸掉旧版本。旧卸载程序用静默模式跑, 配置数据按默认选择保留;
; 旧程序在运行则中止, 并保留旧卸载程序供用户关闭程序后重试。
Function CheckPreviousVersion
  ReadRegStr $0 HKCU "${UNINST_KEY}" "DisplayVersion"
  StrCmp $0 "" done

  ; 用注册表记录的旧安装目录, 用户这次改了目录也能清掉旧版
  ReadRegStr $1 HKCU "${UNINST_KEY}" "InstallLocation"
  StrCmp $1 "" 0 +2
  StrCpy $1 "$INSTDIR"
  IfFileExists "$1\Uninstall.exe" 0 done

  IfSilent do_uninstall
  MessageBox MB_YESNO|MB_ICONQUESTION "检测到已安装的${APP_NAME} $0。$\r$\n$\r$\n是否先卸载旧版本？个人配置数据会保留。" /SD IDYES IDNO done

do_uninstall:
  DetailPrint "正在卸载旧版本 $0 . . ."
  ; _?= 后面的路径不要加引号: 它取命令行剩余部分, 带空格的路径也能整体识别
  ExecWait '"$1\Uninstall.exe" /S _?=$1'

  IfFileExists "$1\${APP_EXE}" 0 old_removed
  MessageBox MB_ICONSTOP "无法替换正在运行的${APP_NAME}。$\r$\n$\r$\n请先退出程序，再重新安装。" /SD IDOK
  Abort

old_removed:
  Delete "$1\Uninstall.exe"
  RMDir "$1"
done:
FunctionEnd

; ---------------------------------------------------------------- 安装

Section "程序文件 (必需)" SEC_MAIN
  SectionIn RO
  SetShellVarContext current
  Call CheckPreviousVersion

  SetOutPath "$INSTDIR"
  ; 排除以前生成的安装包, 避免把上一版 Setup 套进新包
  File /r /x "*-Setup.exe" "${DIST_DIR}\*.*"
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ; 开始菜单快捷方式无条件创建
  CreateShortCut "$SMPROGRAMS\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0

  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${APP_VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${APP_PUBLISHER}"
  ; 控制面板图标取程序 exe 自身, 与程序完全一致
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\${APP_EXE},0"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" $0

  Call RefreshShell
SectionEnd

; 桌面快捷方式默认不勾选
Section /o "桌面快捷方式" SEC_DESKTOP
  SetShellVarContext current
  CreateShortCut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
  Call RefreshShell
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_MAIN} "程序本体、许可文件、开始菜单快捷方式与卸载信息 (必需)。"
  !insertmacro MUI_DESCRIPTION_TEXT ${SEC_DESKTOP} "在桌面创建「${APP_NAME}」快捷方式 (可选)。"
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; ---------------------------------------------------------------- 卸载

Function un.onInit
  SetShellVarContext current
FunctionEnd

Section "Uninstall"
  SetShellVarContext current

  ; 先删 exe: 删不掉说明程序还在运行, 此时中止, 其它文件与注册表原样保留
  IfFileExists "$INSTDIR\${APP_EXE}" 0 exe_removed
  ClearErrors
  Delete "$INSTDIR\${APP_EXE}"
  IfErrors 0 exe_removed
  MessageBox MB_ICONSTOP "无法删除 ${APP_EXE}，程序可能正在运行。$\r$\n$\r$\n请先退出${APP_NAME}，再重新卸载。" /SD IDOK
  Abort

exe_removed:
  MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "是否同时删除配置数据？$\r$\n$\r$\n位置：${CONFIG_DIR}$\r$\n$\r$\n选择「否」会保留设置与数据，以后重新安装可以继续使用。" /SD IDNO IDNO keep_data
  DetailPrint "正在删除配置数据 . . ."
  RMDir /r "${CONFIG_DIR}"

keep_data:
  DetailPrint "正在删除快捷方式 . . ."
  Delete "$DESKTOP\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}.lnk"

  DetailPrint "正在删除安装文件 . . ."
  ; 按实际安装的文件增删, 不要用 RMDir /r
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\Uninstall.exe"
  ; 只删空目录: 用户自己放进安装目录的文件不会被连带清掉
  RMDir "$INSTDIR"

  DeleteRegKey HKCU "${UNINST_KEY}"
  Call un.RefreshShell
SectionEnd

Function un.RefreshShell
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
FunctionEnd
