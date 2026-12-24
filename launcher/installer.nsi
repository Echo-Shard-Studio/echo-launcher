; Windows installer, for one user and without administrator rights.
; makensis -DVERSION=0.1.0 -DPROGRAM=<path of echo-launcher.exe> launcher/installer.nsi
Unicode true
!include MUI2.nsh
!define KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\EchoLauncher"
!define EXE "Echo Launcher.exe"

Name "Echo Launcher"
OutFile "EchoLauncher-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\Echo Launcher"
RequestExecutionLevel user
SetCompressor /SOLID lzma

!define MUI_ICON "images/icon.ico"
!define MUI_UNICON "images/icon.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${EXE}"
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE English
!insertmacro MUI_LANGUAGE French

Section
  SetOutPath $INSTDIR
  ; Windows refuses to overwrite a running program, but lets it be renamed.
  Delete "$INSTDIR\old.exe"
  Rename "$INSTDIR\${EXE}" "$INSTDIR\old.exe"
  File "/oname=${EXE}" "${PROGRAM}"
  Delete "$INSTDIR\old.exe"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$SMPROGRAMS\Echo Launcher.lnk" "$INSTDIR\${EXE}"
  WriteRegStr HKCU "${KEY}" DisplayName "Echo Launcher"
  WriteRegStr HKCU "${KEY}" DisplayVersion "${VERSION}"
  WriteRegStr HKCU "${KEY}" DisplayIcon "$INSTDIR\${EXE}"
  WriteRegStr HKCU "${KEY}" Publisher "Echo Shard Studio"
  WriteRegStr HKCU "${KEY}" UninstallString '"$INSTDIR\Uninstall.exe"'
  WriteRegDWORD HKCU "${KEY}" NoModify 1
  WriteRegDWORD HKCU "${KEY}" NoRepair 1
SectionEnd

; An update is silent, then opens the launcher again.
Function .onInstSuccess
  IfSilent 0 +2
    Exec '"$INSTDIR\${EXE}"'
FunctionEnd

; Events stay in the data folder: they hold the player's worlds.
Section Uninstall
  Delete "$INSTDIR\${EXE}"
  Delete "$INSTDIR\old.exe"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  Delete "$SMPROGRAMS\Echo Launcher.lnk"
  DeleteRegKey HKCU "${KEY}"
SectionEnd
