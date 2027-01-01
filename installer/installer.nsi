; The installer for Windows, for the current user only, so no administrator is needed.
; makensis /DEXE=<path of LectureNexus.exe> /DOUT=<path of the setup> installer.nsi
Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma
RequestExecutionLevel user
!include MUI2.nsh
!include LogicLib.nsh
!include nsDialogs.nsh
!include WordFunc.nsh

!define APP "LectureNexus"
!define AUTHOR "Dikshant Chitara (DC27)"
!define SITE "https://github.com/dikshantchitara/LectureNexus"
; The same entry that the app itself keeps up to date (src/install.rs).
!define ENTRY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP}"
!define AT_SIGN_IN "Software\Microsoft\Windows\CurrentVersion\Run"
!define WEBVIEW "Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"

; Off unless the user ticks it. The tests build a setup that has it on.
!ifndef SETTINGS
  !define SETTINGS "/o"
!endif

!getdllversion "${EXE}" V
!define VERSION "${V1}.${V2}.${V3}"

Name "${APP}"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\${APP}"
BrandingText "${APP} ${VERSION} by Dikshant Chitara"
VIProductVersion "${V1}.${V2}.${V3}.0"
VIAddVersionKey ProductName "${APP}"
VIAddVersionKey FileDescription "${APP} Setup"
VIAddVersionKey FileVersion "${VERSION}"
VIAddVersionKey ProductVersion "${VERSION}"
VIAddVersionKey CompanyName "${AUTHOR}"
VIAddVersionKey LegalCopyright "Copyright (c) 2026 ${AUTHOR}"

!define MUI_ICON "..\src\icons\app.ico"
!define MUI_UNICON "..\src\icons\app.ico"
!define MUI_WELCOMEFINISHPAGE_BITMAP "side.bmp"
!define MUI_UNWELCOMEFINISHPAGE_BITMAP "side.bmp"
!define MUI_ABORTWARNING

; The version that is installed already, or nothing.
Var Installed
Var Uninstall
Page custom ChoosePage ChooseLeave

!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfInstalled
!define MUI_WELCOMEPAGE_TITLE "${APP} ${VERSION}"
!define MUI_WELCOMEPAGE_TEXT "Records lectures, meetings and videos, writes them down on this PC and turns them into notes.$\r$\n$\r$\nIt is installed for you only, with shortcuts in the start menu and on the desktop. If you have it already, it is updated, and your notes, settings and keys stay."
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP}.exe"
!define MUI_FINISHPAGE_LINK "${APP} on GitHub"
!define MUI_FINISHPAGE_LINK_LOCATION "${SITE}"
!insertmacro MUI_PAGE_WELCOME
!define MUI_PAGE_CUSTOMFUNCTION_PRE SkipIfInstalled
!insertmacro MUI_PAGE_LICENSE "..\LICENSE"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!define MUI_COMPONENTSPAGE_SMALLDESC
!define MUI_COMPONENTSPAGE_TEXT_TOP "Your notes, transcripts and videos always stay where they are."
!insertmacro MUI_UNPAGE_COMPONENTS
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  ${If} ${FileExists} "$INSTDIR\${APP}.exe"
    ReadRegStr $Installed HKCU "${ENTRY}" "DisplayVersion"
  ${EndIf}
FunctionEnd

Function SkipIfInstalled
  ${If} $Installed != ""
    Abort
  ${EndIf}
FunctionEnd

Function ChoosePage
  ${If} $Installed == ""
    Abort
  ${EndIf}
  !insertmacro MUI_HEADER_TEXT "${APP} $Installed is installed" "Choose what to do."
  ${VersionCompare} "${VERSION}" "$Installed" $0
  ${If} $0 = 0
    StrCpy $1 "&Repair or reinstall ${APP}"
  ${ElseIf} $0 = 1
    StrCpy $1 "&Update ${APP} to version ${VERSION}"
  ${Else}
    StrCpy $1 "&Go back to the older version ${VERSION}"
  ${EndIf}
  nsDialogs::Create 1018
  Pop $0
  ${NSD_CreateRadioButton} 10u 12u 280u 12u "$1"
  Pop $0
  ${NSD_Check} $0
  ${NSD_SetFocus} $0
  ${NSD_CreateLabel} 22u 26u 268u 20u "Puts the app, its shortcuts and its uninstaller in place again. Your settings stay."
  Pop $0
  ${NSD_CreateRadioButton} 10u 56u 280u 12u "U&ninstall ${APP}"
  Pop $Uninstall
  ${NSD_CreateLabel} 22u 70u 268u 20u "Opens the uninstaller, which asks what to remove."
  Pop $0
  nsDialogs::Show
FunctionEnd

Function ChooseLeave
  ${NSD_GetState} $Uninstall $0
  ${If} $0 = ${BST_CHECKED}
    ; A copy that was installed before this setup existed removes itself in its own way.
    ReadRegStr $0 HKCU "${ENTRY}" "UninstallString"
    Exec $0
    Quit
  ${EndIf}
FunctionEnd

Section "${APP}" Main
  SetOutPath "$INSTDIR"
  File "/oname=${APP}.part" "${EXE}"
  ; Windows lets a running program be renamed, not replaced. The app removes the old one later.
  Delete "$INSTDIR\${APP}.old.exe"
  Rename "$INSTDIR\${APP}.exe" "$INSTDIR\${APP}.old.exe"
  ClearErrors
  Rename "$INSTDIR\${APP}.part" "$INSTDIR\${APP}.exe"
  ${If} ${Errors}
    ; The old one has to work again.
    Rename "$INSTDIR\${APP}.old.exe" "$INSTDIR\${APP}.exe"
    Delete "$INSTDIR\${APP}.part"
    MessageBox MB_ICONSTOP "${APP} cannot be written to $INSTDIR. Close it and try again." /SD IDOK
    SetErrorLevel 2
    Abort
  ${EndIf}
  Delete "$INSTDIR\${APP}.old.exe"

  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortcut "$SMPROGRAMS\${APP}.lnk" "$INSTDIR\${APP}.exe" "" "" "" "" "" "Notes from lectures and meetings"
  CreateShortcut "$DESKTOP\${APP}.lnk" "$INSTDIR\${APP}.exe" "" "" "" "" "" "Notes from lectures and meetings"
  ; It may have been switched on for a copy in the Downloads folder.
  ReadRegStr $0 HKCU "${AT_SIGN_IN}" "${APP}"
  ${If} $0 != ""
    WriteRegStr HKCU "${AT_SIGN_IN}" "${APP}" '"$INSTDIR\${APP}.exe" --tray'
  ${EndIf}

  WriteRegStr HKCU "${ENTRY}" "DisplayName" "${APP}"
  WriteRegStr HKCU "${ENTRY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${ENTRY}" "Publisher" "${AUTHOR}"
  WriteRegStr HKCU "${ENTRY}" "DisplayIcon" '"$INSTDIR\${APP}.exe"'
  WriteRegStr HKCU "${ENTRY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${ENTRY}" "URLInfoAbout" "${SITE}"
  WriteRegStr HKCU "${ENTRY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${ENTRY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${ENTRY}" "NoModify" 1
  WriteRegDWORD HKCU "${ENTRY}" "NoRepair" 1
  SectionGetSize ${Main} $0
  WriteRegDWORD HKCU "${ENTRY}" "EstimatedSize" $0

  ReadRegStr $0 HKLM "SOFTWARE\${WEBVIEW}" "pv"
  ReadRegStr $1 HKCU "Software\${WEBVIEW}" "pv"
  ${If} "$0$1" == ""
    MessageBox MB_YESNO|MB_ICONQUESTION "${APP} shows its window with Microsoft Edge WebView2, which this PC does not have. Download it from Microsoft now?" /SD IDNO IDNO +2
    ExecShell "open" "https://go.microsoft.com/fwlink/p/?LinkId=2124703"
  ${EndIf}
SectionEnd

Section "un.${APP}" UnMain
  SectionIn RO
  ; The app closes itself, except while it records or writes. Then its exe cannot be deleted.
  nsExec::Exec '"$INSTDIR\${APP}.exe" uninstall --quiet'
  Pop $0
  ClearErrors
  Delete "$INSTDIR\${APP}.exe"
  ${If} ${Errors}
    MessageBox MB_ICONSTOP "${APP} is still recording or working on a file. Finish that first, then remove it." /SD IDOK
    SetErrorLevel 2
    Abort
  ${EndIf}
  Delete "$INSTDIR\${APP}.old.exe"
  Delete "$INSTDIR\${APP}.part"
  Delete "$INSTDIR\uninstall.exe"
  ; Only goes if nothing else is in it.
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\${APP}.lnk"
  Delete "$DESKTOP\${APP}.lnk"
  DeleteRegValue HKCU "${AT_SIGN_IN}" "${APP}"
  DeleteRegKey HKCU "Software\Classes\AppUserModelId\${APP}"
  DeleteRegKey HKCU "${ENTRY}"
SectionEnd

Section ${SETTINGS} "un.Settings and keys" UnSettings
  RMDir /r "$LOCALAPPDATA\${APP}\data"
  RMDir /r "$APPDATA\${APP}\config"
  RMDir "$LOCALAPPDATA\${APP}"
  RMDir "$APPDATA\${APP}"
  ; The keys are in Windows Credential Manager, as "LectureNexus/<service>".
  System::Call 'advapi32::CredEnumerateW(w "${APP}/*", i 0, *i .r1, *p .r2) i .r0'
  ${If} $0 <> 0
    StrCpy $3 $2
    ${DoWhile} $1 > 0
      System::Call '*$3(p .r4)'
      System::Call '*$4(i, i .r5, w .r6)'
      System::Call 'advapi32::CredDeleteW(w r6, i r5, i 0)'
      IntOp $3 $3 + 4
      IntOp $1 $1 - 1
    ${Loop}
    System::Call 'advapi32::CredFree(p r2)'
  ${EndIf}
SectionEnd

!insertmacro MUI_UNFUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${UnMain} "The app, its shortcuts and its entry under Installed apps."
  !insertmacro MUI_DESCRIPTION_TEXT ${UnSettings} "Also your settings, the AI keys and the Notion connection. Leave this off if you may install it again."
!insertmacro MUI_UNFUNCTION_DESCRIPTION_END
