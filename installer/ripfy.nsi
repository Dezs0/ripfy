; Instalador de Ripfy (por usuario: no pide permisos de administrador)
Unicode true
!include "MUI2.nsh"

!ifndef VERSION
  !define VERSION "0.5.2"
!endif
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Ripfy"

Name "Ripfy"
OutFile "..\target\Ripfy-Setup-${VERSION}.exe"
InstallDir "$LOCALAPPDATA\Programs\Ripfy"
InstallDirRegKey HKCU "Software\Ripfy" "InstallDir"
RequestExecutionLevel user
SetCompressor /SOLID lzma
!define MUI_ICON "..\assets\ripfy.ico"
!define MUI_UNICON "..\assets\ripfy.ico"

!define MUI_FINISHPAGE_RUN "$INSTDIR\ripfy.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Abrir Ripfy"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "Spanish"

Section "Ripfy"
  SetOutPath "$INSTDIR"
  File "..\target\x86_64-pc-windows-gnu\release\ripfy.exe"
  WriteUninstaller "$INSTDIR\Desinstalar.exe"
  CreateShortcut "$SMPROGRAMS\Ripfy.lnk" "$INSTDIR\ripfy.exe"
  CreateShortcut "$DESKTOP\Ripfy.lnk" "$INSTDIR\ripfy.exe"
  WriteRegStr HKCU "Software\Ripfy" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "Ripfy"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "Ripfy"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\ripfy.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\Desinstalar.exe"'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  Delete "$INSTDIR\ripfy.exe"
  Delete "$INSTDIR\Desinstalar.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Ripfy.lnk"
  Delete "$DESKTOP\Ripfy.lnk"
  DeleteRegKey HKCU "${UNINST_KEY}"
  DeleteRegKey HKCU "Software\Ripfy"
  ; La sesión guardada (%APPDATA%\ripfy) se conserva por si reinstalas.
SectionEnd
