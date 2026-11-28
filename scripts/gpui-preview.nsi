Unicode True
Name "Daily GPUI Preview"
OutFile "${OUTPUT}\Daily-GPUI-Preview-${VERSION}-x64.exe"
InstallDir "$LOCALAPPDATA\Programs\Daily GPUI Preview"
RequestExecutionLevel user
Icon "${ROOT}\build\icons\icon.ico"
Page directory
Page instfiles

Section
  SetOutPath "$INSTDIR"
  File "${NATIVE}\target\x86_64-pc-windows-msvc\release\daily-desktop-gpui.exe"
  File "${ROOT}\target\x86_64-pc-windows-msvc\release\daily-app-server.exe"
  CreateShortcut "$SMPROGRAMS\Daily GPUI Preview.lnk" "$INSTDIR\daily-desktop-gpui.exe"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
SectionEnd

Section "Uninstall"
  Delete "$SMPROGRAMS\Daily GPUI Preview.lnk"
  Delete "$INSTDIR\daily-desktop-gpui.exe"
  Delete "$INSTDIR\daily-app-server.exe"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
