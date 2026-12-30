; Installer for Xuan. Built by build.ps1, which passes VERSION and OUTPUT.
Unicode true
ManifestDPIAware true
!include MUI2.nsh
!include LogicLib.nsh
!include FileFunc.nsh

!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\Xuan"

Name "Xuan"
OutFile "${OUTPUT}"
SetCompressor /SOLID lzma
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\Xuan"
; An update goes where Xuan already is.
InstallDirRegKey HKCU "${UNINSTALL}" "InstallLocation"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Xuan"
VIAddVersionKey "FileDescription" "Xuan 安装程序"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" ""

!define MUI_ICON "..\assets\xuan.ico"
!define MUI_UNICON "..\assets\xuan.ico"
!define MUI_ABORTWARNING
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "启动 Xuan"
!define MUI_FINISHPAGE_RUN_FUNCTION Launch
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE CheckDirectory
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

; Through Explorer, so that Xuan never inherits administrator rights from the installer.
Function Launch
  Exec '"$WINDIR\explorer.exe" "$INSTDIR\xuan.exe"'
FunctionEnd

Function CheckDirectory
  ClearErrors
  CreateDirectory "$INSTDIR"
  FileOpen $0 "$INSTDIR\write-test.tmp" w
  ${If} ${Errors}
    MessageBox MB_OKCANCEL|MB_ICONINFORMATION "安装到这个位置需要管理员权限。" IDOK elevate
    Abort
    elevate:
    ClearErrors
    ExecShell "runas" "$EXEPATH" "/D=$INSTDIR"
    ${If} ${Errors}
      Abort
    ${EndIf}
    Quit
  ${EndIf}
  FileClose $0
  Delete "$INSTDIR\write-test.tmp"
FunctionEnd

Section
  SetOutPath "$INSTDIR"
  FindWindow $R0 "XuanDaemon"
  ${If} ${FileExists} "$INSTDIR\xuan.exe"
    ExecWait '"$INSTDIR\xuan.exe" --quit'
  ${EndIf}
  File "..\target\release\xuan.exe"
  File "..\LICENSE"
  File "..\LICENSES.md"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\Xuan.lnk" "$INSTDIR\xuan.exe"
  ; Explorer remembers icons, so it has to be told that they may have changed.
  System::Call 'shell32::SHChangeNotify(i 0x2000, i 5, w "$INSTDIR\xuan.exe", p 0)'
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'

  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "Xuan"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\xuan.exe"
  WriteRegStr HKCU "${UNINSTALL}" "Publisher" "Xuan"
  WriteRegStr HKCU "${UNINSTALL}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/M=*.exe /S=0K /G=0" $0 $1 $2
  WriteRegDWORD HKCU "${UNINSTALL}" "EstimatedSize" $0

  ; A silent update has no last page that offers to start Xuan again.
  ${If} ${Silent}
  ${AndIf} $R0 <> 0
    Call Launch
  ${EndIf}
SectionEnd

Section Uninstall
  StrCpy $0 ""
  MessageBox MB_YESNO|MB_ICONQUESTION "要保留剪贴板历史吗？$\n$\n保留后，重新安装到同一位置就能继续使用。" /SD IDYES IDYES keep
  StrCpy $0 "--delete-data"
  keep:
  ClearErrors
  ExecWait '"$INSTDIR\xuan.exe" --uninstall $0' $1
  ${If} ${Errors}
  ${OrIf} $1 <> 0
    MessageBox MB_YESNO|MB_ICONEXCLAMATION "没能恢复所有系统设置（例如 Win+V 或开机自启动）。仍然卸载吗？" /SD IDYES IDYES continue
    Abort
    continue:
    ; It was kept so far, in case the answer is no.
    ${If} $0 != ""
      ExecWait '"$INSTDIR\xuan.exe" --delete-history'
    ${EndIf}
  ${EndIf}
  Delete "$SMPROGRAMS\Xuan.lnk"
  Delete "$INSTDIR\xuan.exe"
  Delete "$INSTDIR\uninstall.exe"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\LICENSES.md"
  ; Stays when the history is still in it.
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${UNINSTALL}"
SectionEnd
