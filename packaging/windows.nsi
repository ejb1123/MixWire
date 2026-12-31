Unicode true
RequestExecutionLevel user
Name "MixWire"
OutFile "..\target\dist\MixWire-windows-x64-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\MixWire"
Icon "MixWire.ico"
UninstallIcon "MixWire.ico"
!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\MixWire"
Page directory
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles
Section
  SetOutPath "$INSTDIR"
  File "..\target\release\mixwire.exe"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$SMPROGRAMS\MixWire.lnk" "$INSTDIR\mixwire.exe"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "MixWire"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\mixwire.exe"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
SectionEnd
Section "Uninstall"
  Delete "$SMPROGRAMS\MixWire.lnk"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "MixWire"
  DeleteRegKey HKCU "${UNINSTALL}"
  Delete "$INSTDIR\mixwire.exe"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
