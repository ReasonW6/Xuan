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
!define MUI_PAGE_CUSTOMFUNCTION_SHOW HideRun
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

; The window of the Xuan that was running before, or 0.
Var Before

!macro SharedFunctions un
; Through Explorer, so that Xuan never inherits administrator rights from the installer.
Function ${un}Launch
  Exec '"$WINDIR\explorer.exe" "$INSTDIR\xuan.exe"'
FunctionEnd

; Nobody has Win+V while Xuan does not run, and only the new version replaces the protected copy. So
; Xuan starts again if it was running: after an update, and if it stays because something failed.
Function ${un}LaunchAgain
  ${If} $Before <> 0
  ${AndIf} ${FileExists} "$INSTDIR\xuan.exe"
    Call ${un}Launch
  ${EndIf}
FunctionEnd

; Sets the error flag if not.
Function ${un}CanWrite
  ClearErrors
  FileOpen $1 "$INSTDIR\write-test.tmp" w
  ${If} ${Errors}
    ; To ask for it has cleared it.
    SetErrors
  ${Else}
    FileClose $1
    Delete "$INSTDIR\write-test.tmp"
    ClearErrors
  ${EndIf}
FunctionEnd
!macroend
!insertmacro SharedFunctions ""
!insertmacro SharedFunctions "un."

; The last page does not offer what has been done.
Function HideRun
  ${If} $Before <> 0
    SendMessage $mui.FinishPage.Run ${BM_SETCHECK} ${BST_UNCHECKED} 0
    ShowWindow $mui.FinishPage.Run ${SW_HIDE}
  ${EndIf}
FunctionEnd

Function CheckDirectory
  CreateDirectory "$INSTDIR"
  Call CanWrite
  ${If} ${Errors}
    MessageBox MB_OKCANCEL|MB_ICONINFORMATION "安装到这个位置需要管理员权限，开始安装后会请求一次。" IDOK continue
    Abort
    continue:
  ${EndIf}
FunctionEnd

; Only administrators can write to Program Files. Everything else belongs to this user, and the
; administrator may be somebody else, so just this part runs with those rights. It creates the file that
; is named behind /files if it worked.
Function .onInit
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/files=" $1
  ${IfNot} ${Errors}
    Call WriteFiles
    ${IfNot} ${Errors}
      FileOpen $0 $1 w
      FileClose $0
    ${EndIf}
    Quit
  ${EndIf}
FunctionEnd

Function WriteFiles
  ClearErrors
  SetOutPath "$INSTDIR"
  ; NSIS would offer to go on without a file that is in use, and does so by itself in a silent update.
  SetOverwrite try
  File "..\target\release\xuan.exe"
  ${If} ${Errors}
    ; The uninstaller of this version would ask the program of the last one for what it does not know.
    SetErrors
    Return
  ${EndIf}
  File "..\LICENSE"
  File "..\LICENSES.md"
  ; Xuan works without the new ones, for example while they are read.
  ClearErrors
  WriteUninstaller "$INSTDIR\uninstall.exe"
FunctionEnd

Section
  FindWindow $Before "XuanDaemon"
  ${If} ${FileExists} "$INSTDIR\xuan.exe"
    ExecWait '"$INSTDIR\xuan.exe" --quit'
  ${EndIf}
  files:
  CreateDirectory "$INSTDIR"
  Call CanWrite
  ${If} ${Errors}
    InitPluginsDir
    Delete "$PLUGINSDIR\done"
    ExecShellWait "runas" "$EXEPATH" '/files="$PLUGINSDIR\done" /D=$INSTDIR'
    ClearErrors
    ${IfNot} ${FileExists} "$PLUGINSDIR\done"
      SetErrors
    ${EndIf}
  ${Else}
    Call WriteFiles
  ${EndIf}
  ${If} ${Errors}
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "无法写入 $INSTDIR 中的程序文件。可能没有获得管理员权限，或者它们正被其他程序使用。" /SD IDCANCEL IDRETRY files
    Call LaunchAgain
    Abort
  ${EndIf}
  ; One from another folder would only be told to open its panel.
  FindWindow $0 "XuanDaemon"
  ${If} $0 <> 0
    ExecWait '"$INSTDIR\xuan.exe" --quit'
  ${EndIf}
  ; The shortcut starts in this folder.
  SetOutPath "$INSTDIR"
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

  Call LaunchAgain
SectionEnd

; The same for deleting them.
Function un.onInit
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/files" $1
  ${IfNot} ${Errors}
    Call un.DeleteFiles
    Quit
  ${EndIf}
FunctionEnd

Function un.DeleteFiles
  Delete "$INSTDIR\xuan.exe"
  ; Otherwise it can still be uninstalled later.
  ${IfNot} ${FileExists} "$INSTDIR\xuan.exe"
    Delete "$INSTDIR\uninstall.exe"
    Delete "$INSTDIR\LICENSE"
    Delete "$INSTDIR\LICENSES.md"
    ; Stays when the history is still in it.
    RMDir "$INSTDIR"
  ${EndIf}
FunctionEnd

Section Uninstall
  FindWindow $Before "XuanDaemon"
  StrCpy $0 ""
  MessageBox MB_YESNO|MB_ICONQUESTION "要保留剪贴板历史吗？$\n$\n保留后，重新安装到同一位置就能继续使用。" /SD IDYES IDYES keep
  StrCpy $0 "--delete-data"
  keep:
  ClearErrors
  ExecWait '"$INSTDIR\xuan.exe" --uninstall $0' $1
  ${If} ${Errors}
  ${OrIf} $1 <> 0
    MessageBox MB_YESNO|MB_ICONEXCLAMATION "没能恢复所有系统设置（例如 Win+V 或开机自启动）。仍然卸载吗？" /SD IDYES IDYES continue
    Call un.LaunchAgain
    Abort
    continue:
    ; It was kept so far, in case the answer is no.
    ${If} $0 != ""
      ExecWait '"$INSTDIR\xuan.exe" --delete-history'
    ${EndIf}
  ${EndIf}
  ${IfNot} ${Silent}
    ExecWait '"$INSTDIR\xuan.exe" --return-win-v'
  ${EndIf}
  ; The folder that a program works in cannot be deleted.
  SetOutPath "$TEMP"
  files:
  Call un.CanWrite
  ${If} ${Errors}
    ClearErrors
    ExecShellWait "runas" "$EXEPATH" "/files _?=$INSTDIR"
  ${Else}
    Call un.DeleteFiles
    ClearErrors
  ${EndIf}
  ${If} ${Errors}
  ${OrIf} ${FileExists} "$INSTDIR\xuan.exe"
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "无法删除 $INSTDIR 中的程序文件。可能没有获得管理员权限，或者它们正被其他程序使用。" /SD IDCANCEL IDRETRY files
    Call un.LaunchAgain
    Abort
  ${EndIf}
  Delete "$SMPROGRAMS\Xuan.lnk"
  DeleteRegKey HKCU "${UNINSTALL}"
SectionEnd
