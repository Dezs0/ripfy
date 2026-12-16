; Instalador de Ripfy (por usuario: no pide permisos de administrador)
Unicode true
!include "MUI2.nsh"

!ifndef VERSION
  !define VERSION "1.0.1"
!endif
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ripfy NOPREMIUM"

Name "Ripfy NOPREMIUM"
OutFile "..\target\Ripfy-NOPREMIUM-Setup-${VERSION}.exe"
InstallDir "$LOCALAPPDATA\Programs\Ripfy NOPREMIUM"
InstallDirRegKey HKCU "Software\Ripfy NOPREMIUM" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma
!define MUI_ICON "..\assets\ripfy.ico"
!define MUI_UNICON "..\assets\ripfy.ico"

!define MUI_FINISHPAGE_RUN "$INSTDIR\ripfy-nopremium.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Abrir Ripfy NOPREMIUM"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "Spanish"

Section "Ripfy"
  SetOutPath "$INSTDIR"
  File "..\target\x86_64-pc-windows-gnu\release\ripfy-nopremium.exe"
  WriteUninstaller "$INSTDIR\Desinstalar.exe"
  CreateShortcut "$SMPROGRAMS\Ripfy NOPREMIUM.lnk" "$INSTDIR\ripfy-nopremium.exe"
  CreateShortcut "$DESKTOP\Ripfy NOPREMIUM.lnk" "$INSTDIR\ripfy-nopremium.exe"
  WriteRegStr HKCU "Software\Ripfy NOPREMIUM" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "Ripfy NOPREMIUM"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "Ripfy"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\ripfy-nopremium.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\Desinstalar.exe"'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\ripfy-nopremium.exe"
  Delete "$INSTDIR\Desinstalar.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Ripfy NOPREMIUM.lnk"
  Delete "$DESKTOP\Ripfy NOPREMIUM.lnk"
  DeleteRegKey HKCU "${UNINST_KEY}"
  DeleteRegKey HKCU "Software\Ripfy NOPREMIUM"
  ; La sesión guardada (%APPDATA%\ripfy) se conserva por si reinstalas.
SectionEnd
