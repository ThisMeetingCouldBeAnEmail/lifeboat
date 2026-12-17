; Lifeboat for Windows: the setup program.
;
; It installs for the current user only (no administrator password), into
; %LOCALAPPDATA%\Programs\Lifeboat, like most modern Windows apps. Settings live in
; %APPDATA%\Lifeboat and are left alone by both setup and uninstall, and so are the
; backups themselves: removing the program never removes anything you backed up.
;
; Built by dist/windows/build.sh (Linux) or build.ps1 (Windows), which pass:
;   VERSION  e.g. 5.0.0
;   STAGE    folder with Lifeboat.exe, LICENSE.txt and fonts\
;   OUT      the setup file to write

Unicode true
SetCompressor /SOLID lzma
!include "MUI2.nsh"

Name "Lifeboat"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\Lifeboat"
InstallDirRegKey HKCU "Software\Lifeboat" "InstallDir"
RequestExecutionLevel user
BrandingText "Lifeboat ${VERSION}"

VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Lifeboat"
VIAddVersionKey "FileDescription" "Lifeboat setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "GNU General Public License v3 or later"

!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Lifeboat"
!define MUI_ICON "${STAGE}\lifeboat.ico"
!define MUI_UNICON "${STAGE}\lifeboat.ico"
!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TEXT "This installs Lifeboat ${VERSION} for your user account.$\r$\n$\r$\nLifeboat backs up your folders to a drive or network share, keeps restore points, and checks that they can be restored.$\r$\n$\r$\nIf Lifeboat is open, close it first. Backups that are running keep running."
!define MUI_FINISHPAGE_RUN "$INSTDIR\Lifeboat.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Open Lifeboat"

; The GPL sets the terms for copying and changing Lifeboat, not for using it, so this
; page informs rather than asks for agreement.
!define MUI_LICENSEPAGE_TEXT_TOP "Lifeboat is free software under the GNU General Public License."
!define MUI_LICENSEPAGE_TEXT_BOTTOM "You do not need to accept this license to use Lifeboat. It says what you may do when you copy, change or pass it on."
!define MUI_LICENSEPAGE_BUTTON "$(^NextBtn)"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${STAGE}\LICENSE.txt"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Section "Lifeboat"
  SetOutPath "$INSTDIR"
  ; If Windows says the file is in use, a Lifeboat window or backup still runs:
  ; close the window, wait for the backup, then choose Retry.
  File "${STAGE}\Lifeboat.exe"
  File "${STAGE}\LICENSE.txt"
  File "${STAGE}\lifeboat.ico"
  SetOutPath "$INSTDIR\fonts"
  File /nonfatal "${STAGE}\fonts\*.*"
  SetOutPath "$INSTDIR"

  CreateShortcut "$SMPROGRAMS\Lifeboat.lnk" "$INSTDIR\Lifeboat.exe" "" "$INSTDIR\lifeboat.ico"
  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ; what Settings > Apps shows
  WriteRegStr HKCU "Software\Lifeboat" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "Lifeboat"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "Lifeboat"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\lifeboat.ico"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "EstimatedSize" 30000
SectionEnd

Section "Uninstall"
  ; the five-minute task would otherwise keep calling a program that is gone
  ExecWait '"$INSTDIR\Lifeboat.exe" scheduler --remove'
  Delete "$INSTDIR\Lifeboat.exe"
  Delete "$INSTDIR\LICENSE.txt"
  Delete "$INSTDIR\lifeboat.ico"
  RMDir /r "$INSTDIR\fonts"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Lifeboat.lnk"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegKey HKCU "Software\Lifeboat"
  ; %APPDATA%\Lifeboat (jobs, places, passwords) and every backup stay where they are
SectionEnd
