; NeoMidra Windows Installer (Rust port)
; NSIS MUI2 script — 64-bit, user-level, zlib compression
;
; Adapted from the Python app's installer.nsi. The Rust build is a
; single native executable, so the Python-era .NET 9 / VC++ runtime
; sections are gone: the installer copies neomidra.exe, bundles the
; icon, creates shortcuts and an uninstaller, and writes the
; Add/Remove Programs entries. It registers NO midra:// handler
; (excluded in v1).
;
; Build the release binary first, then compile from anywhere with:
;   makensis crates\app\packaging\installer.nsi
; The setup executable is written next to this script as
; NeoMidra-<VERSION>-Setup.exe. Override the version with
; /DVERSION=x.y.z or the exe location with /DNEOMIDRA_EXE=<path>.

!define APPNAME    "NeoMidra"
!define COMPANY    "drappula"
!ifndef VERSION
  !define VERSION  "0.1.0"
!endif
!define EXENAME    "neomidra.exe"
!define PUBLISHER  "drappula"

!ifndef NEOMIDRA_EXE
  !define NEOMIDRA_EXE "${__FILEDIR__}\..\..\..\target\release\neomidra.exe"
!endif

Name "${APPNAME}"
OutFile "${__FILEDIR__}\NeoMidra-${VERSION}-Setup.exe"

InstallDir "$LOCALAPPDATA\${APPNAME}"
InstallDirRegKey HKCU "Software\${COMPANY}\${APPNAME}" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID zlib
BrandingText "${APPNAME} ${VERSION}"

; ============================================================
; MUI2
; ============================================================
!include "MUI2.nsh"
!include "x64.nsh"
!include "Sections.nsh"
!include "FileFunc.nsh"

!define MUI_ABORTWARNING
!define MUI_ICON    "${__FILEDIR__}\..\..\..\assets\NeoMidra.ico"
!define MUI_UNICON  "${__FILEDIR__}\..\..\..\assets\NeoMidra.ico"

!define MUI_WELCOMEPAGE_TITLE     "Install ${APPNAME} ${VERSION}"
!define MUI_WELCOMEPAGE_TEXT      "This will install ${APPNAME} ${VERSION} on your computer.$\r$\n$\r$\nClick Next to continue."
!define MUI_FINISHPAGE_RUN        "$INSTDIR\${EXENAME}"
!define MUI_FINISHPAGE_RUN_TEXT   "Launch ${APPNAME}"
!define MUI_FINISHPAGE_LINK       "Visit GitHub"
!define MUI_FINISHPAGE_LINK_LOCATION "https://github.com/drappula/NeoMidra-rs"

; Installer pages
!insertmacro MUI_PAGE_WELCOME
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE "DirectoryLeave"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

; Uninstaller pages
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

; ============================================================
; .onInit — require 64-bit Windows
; ============================================================
Function .onInit
    ${Unless} ${RunningX64}
        MessageBox MB_OK|MB_ICONSTOP "This installer requires a 64-bit version of Windows."
        Abort
    ${EndUnless}
FunctionEnd

; ============================================================
; DirectoryLeave — runs when the user clicks Next on the install
; directory page. If the chosen folder isn't already a dedicated
; NeoMidra dir, offer to append \NeoMidra instead of installing
; into the shared folder. No takes them back to the picker.
; ============================================================
Function DirectoryLeave
    ${GetFileName} "$INSTDIR" $0
    StrCmp $0 "${APPNAME}" dir_leave_ok
    ; Strip a trailing backslash so the append doesn't double up
    StrCpy $1 "$INSTDIR" 1 -1
    StrCmp $1 "\" 0 dir_leave_no_slash
    StrCpy $INSTDIR "$INSTDIR" -1
dir_leave_no_slash:
    MessageBox MB_YESNO|MB_ICONQUESTION "NeoMidra must be installed into a dedicated folder named ${APPNAME}.$\r$\n$\r$\nInstall into this folder instead?$\r$\n$INSTDIR\${APPNAME}$\r$\n$\r$\nYes = use that folder$\r$\nNo = go back and change the location" IDYES dir_leave_append
    Abort
dir_leave_append:
    StrCpy $INSTDIR "$INSTDIR\${APPNAME}"
dir_leave_ok:
FunctionEnd

; ============================================================
; WaitForExeUnlock — poll until $INSTDIR\neomidra.exe can be opened
; for writing again. taskkill is asynchronous: the process may be
; dying (and the OS/AV may hold the image locked) for a beat after
; the kill returns, and a fixed sleep races that — the File copy
; then fails with "error opening file for writing" even though
; NeoMidra is already gone. Polls up to 10s, then gives up and lets
; the caller's File/RMDir surface its own error.
; ============================================================
Function WaitForExeUnlock
    Push $0
    Push $1
    StrCpy $1 0
  wait_unlock_loop:
    FileOpen $0 "$INSTDIR\${EXENAME}" a
    IfErrors wait_unlock_locked
    FileClose $0
    Goto wait_unlock_done
  wait_unlock_locked:
    Sleep 500
    IntOp $1 $1 + 1
    IntCmp $1 20 wait_unlock_done
    Goto wait_unlock_loop
  wait_unlock_done:
    Pop $1
    Pop $0
FunctionEnd

; Uninstaller twin of WaitForExeUnlock (NSIS functions called from
; the uninstaller must carry the un. prefix).
Function un.WaitForExeUnlock
    Push $0
    Push $1
    StrCpy $1 0
  un_wait_unlock_loop:
    FileOpen $0 "$INSTDIR\${EXENAME}" a
    IfErrors un_wait_unlock_locked
    FileClose $0
    Goto un_wait_unlock_done
  un_wait_unlock_locked:
    Sleep 500
    IntOp $1 $1 + 1
    IntCmp $1 20 un_wait_unlock_done
    Goto un_wait_unlock_loop
  un_wait_unlock_done:
    Pop $1
    Pop $0
FunctionEnd

; ============================================================
; Main install section
; ============================================================
; Refuse to install into a folder that isn't named NeoMidra.
; The uninstaller wipes its install dir recursively, so it must
; always be a dedicated folder — never a shared one whose other
; contents would be taken down with it on uninstall.
Section "NeoMidra (required)" SEC_MAIN
    SectionIn RO

    ${GetFileName} "$INSTDIR" $0
    StrCmp $0 "${APPNAME}" install_dir_ok
    MessageBox MB_OK|MB_ICONSTOP "NeoMidra must be installed into a dedicated folder named ${APPNAME}.$\r$\n$\r$\nChosen: $INSTDIR$\r$\n$\r$\nInstall aborted — nothing was written."
    Abort
install_dir_ok:

    ; Stop a running instance first — its EXE is locked and the
    ; install would fail with "Error opening file for writing".
    ; taskkill returns before the lock clears, so poll for the
    ; unlock instead of sleeping a fixed beat.
    nsExec::ExecToLog 'taskkill /F /IM "${EXENAME}" /T'
    IfFileExists "$INSTDIR\${EXENAME}" install_exe_present
    Goto install_skip_wait
  install_exe_present:
    Call WaitForExeUnlock
  install_skip_wait:

    SetOutPath "$INSTDIR"
    File /oname=${EXENAME} "${NEOMIDRA_EXE}"

    ; Bundle the icon at root so shortcuts and ARP show it
    File /oname=NeoMidra.ico "${__FILEDIR__}\..\..\..\assets\NeoMidra.ico"

    WriteUninstaller "$INSTDIR\Uninstall.exe"

    ; Add/Remove Programs (64-bit registry hive)
    SetRegView 64
    WriteRegStr  HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "DisplayName"      "${APPNAME}"
    WriteRegStr  HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "DisplayVersion"   "${VERSION}"
    WriteRegStr  HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "Publisher"        "${PUBLISHER}"
    WriteRegStr  HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "DisplayIcon"      "$INSTDIR\NeoMidra.ico"
    WriteRegStr  HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "UninstallString"  '"$INSTDIR\Uninstall.exe"'
    WriteRegStr  HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
    WriteRegStr  HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "InstallLocation" "$INSTDIR"
    WriteRegStr  HKCU "Software\${COMPANY}\${APPNAME}" "InstallDir" "$INSTDIR"


SectionEnd

; ============================================================
; Optional: Desktop shortcut
; ============================================================
Section "Desktop Shortcut" SEC_DESKTOP
    CreateShortcut "$DESKTOP\${APPNAME}.lnk" "$INSTDIR\${EXENAME}" "" "$INSTDIR\NeoMidra.ico"
SectionEnd

; ============================================================
; Optional: Start Menu shortcut
; ============================================================
Section "Start Menu Shortcut" SEC_STARTMENU
    CreateDirectory "$SMPROGRAMS\${APPNAME}"
    CreateShortcut  "$SMPROGRAMS\${APPNAME}\${APPNAME}.lnk"  "$INSTDIR\${EXENAME}" "" "$INSTDIR\NeoMidra.ico"
    CreateShortcut  "$SMPROGRAMS\${APPNAME}\Uninstall.lnk"   "$INSTDIR\Uninstall.exe"
SectionEnd

; ============================================================
; Section descriptions shown in the Components page
; ============================================================
!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
    !insertmacro MUI_DESCRIPTION_TEXT ${SEC_MAIN}      "Core application files. Required."
    !insertmacro MUI_DESCRIPTION_TEXT ${SEC_DESKTOP}   "Add a shortcut on your Desktop."
    !insertmacro MUI_DESCRIPTION_TEXT ${SEC_STARTMENU} "Add a shortcut in the Start Menu."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

; ============================================================
; Uninstaller
; ============================================================
; un.onInit — never let the uninstaller delete a folder that isn't
; a real, dedicated NeoMidra install. Two guards:
;   1. Target = InstallDir written at install time. $EXEDIR is useless
;      here: NSIS copies the uninstaller to %TEMP%\~nsuN.tmp and runs
;      it there, so $EXEDIR is the temp dir, not the install dir.
;   2. The folder must be named "NeoMidra" AND contain the app exe.
;      Presence of the exe alone is not enough: picking a folder that
;      merely contains the exe next to other data still passes an exe
;      check, then RMDir /r removes everything inside it. The name
;      requirement proves the folder is dedicated.
Function un.onInit
    SetRegView 64
    ReadRegStr $INSTDIR HKCU "Software\${COMPANY}\${APPNAME}" "InstallDir"
    StrCmp $INSTDIR "" 0 un_have_dir
    ; Registry gone (or never written): fall back to the ARP entry.
    ReadRegStr $INSTDIR HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}" "InstallLocation"
un_have_dir:
    ${GetFileName} "$INSTDIR" $0
    StrCmp $0 "${APPNAME}" 0 un_bad
    IfFileExists "$INSTDIR\${EXENAME}" un_ok
un_bad:
    MessageBox MB_OK|MB_ICONSTOP "NeoMidra install folder not found:$\r$\n$INSTDIR$\r$\n$\r$\nUninstall aborted — nothing was deleted."
    Abort
un_ok:
FunctionEnd

Section "Uninstall"
    ; Terminate the app before deleting files, then wait for the
    ; exe lock to actually clear (see WaitForExeUnlock).
    nsExec::ExecToLog 'taskkill /F /IM "${EXENAME}" /T'
    Call un.WaitForExeUnlock

    ; Remove files
    RMDir /r "$INSTDIR"

    ; Remove shortcuts
    Delete "$DESKTOP\${APPNAME}.lnk"
    Delete "$SMPROGRAMS\${APPNAME}\${APPNAME}.lnk"
    Delete "$SMPROGRAMS\${APPNAME}\Uninstall.lnk"
    RMDir  "$SMPROGRAMS\${APPNAME}"

    ; Remove registry keys (64-bit registry hive)
    SetRegView 64
    DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APPNAME}"
    DeleteRegKey HKCU "Software\${COMPANY}\${APPNAME}"

    ; Prompt to clean LumaCore DLLs from Steam folder
    ReadRegStr $0 HKLM "SOFTWARE\WOW6432Node\Valve\Steam" "InstallPath"
    StrCmp $0 "" try_hkcu_steam
    Goto ask_clean_dlls
try_hkcu_steam:
    ReadRegStr $0 HKCU "Software\Valve\Steam" "SteamPath"
    StrCmp $0 "" done_clean_dlls ask_clean_dlls
ask_clean_dlls:
    IfFileExists "$0\steam.exe" 0 try_steamapps
    MessageBox MB_YESNO "Remove LumaCore files from Steam folder ($0)?$\nThis will delete:$\n  - LumaCore.dll$\n  - LumaCorePayload.dll$\n  - xinput1_4.dll$\n  - dwmapi.dll (legacy)$\n  - version.dll$\n  - bin\lcoverlay.dll$\n$\nSelect Yes to clean these files." IDNO done_clean_dlls
    Delete "$0\LumaCore.dll"
    Delete "$0\LumaCorePayload.dll"
    ; legacy dwmapi proxy — removed when found, never installed
    Delete "$0\dwmapi.dll"
    Delete "$0\xinput1_4.dll"
    Delete "$0\version.dll"
    Delete "$0\bin\lcoverlay.dll"
    RMDir "$0\bin"
    Goto done_clean_dlls
try_steamapps:
    ; try common alternate paths
    IfFileExists "$PROGRAMFILES64\Steam\steam.exe" 0 try_programfiles
    StrCpy $0 "$PROGRAMFILES64\Steam"
    MessageBox MB_YESNO "Remove LumaCore files from Steam folder ($0)?$\n...$\nSelect Yes to clean." IDNO done_clean_dlls
    Delete "$0\LumaCore.dll"
    Delete "$0\LumaCorePayload.dll"
    ; legacy dwmapi proxy — removed when found, never installed
    Delete "$0\dwmapi.dll"
    Delete "$0\xinput1_4.dll"
    Delete "$0\version.dll"
    Delete "$0\bin\lcoverlay.dll"
    RMDir "$0\bin"
    Goto done_clean_dlls
try_programfiles:
    IfFileExists "$PROGRAMFILES\Steam\steam.exe" 0 done_clean_dlls
    StrCpy $0 "$PROGRAMFILES\Steam"
    MessageBox MB_YESNO "Remove LumaCore files from Steam folder ($0)?$\n...$\nSelect Yes to clean." IDNO done_clean_dlls
    Delete "$0\LumaCore.dll"
    Delete "$0\LumaCorePayload.dll"
    ; legacy dwmapi proxy — removed when found, never installed
    Delete "$0\dwmapi.dll"
    Delete "$0\xinput1_4.dll"
    Delete "$0\version.dll"
    Delete "$0\bin\lcoverlay.dll"
    RMDir "$0\bin"
done_clean_dlls:
SectionEnd
