Unicode true
RequestExecutionLevel user
Name "${NAME}"
OutFile "..\bundle\${PREFIX}_x64-setup.exe"
InstallDir "$LOCALAPPDATA\${NAME}"
Icon "icon.ico"
UninstallIcon "icon.ico"
AllowSkipFiles off
!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\${NAME}"
InstallDirRegKey HKCU "${UNINSTALL}" "UninstallString"

; The updater launches us just before exiting. Wait for write access to
; this installation only, so an open Preview never blocks stable updates.
Function WaitForExit
  IfFileExists "$INSTDIR\$0" 0 done
  StrCpy $1 120
  retry:
    System::Call 'kernel32::CreateFileW(w "$INSTDIR\$0", i 0x40000000, i 0, p 0, i 3, i 0, p 0) p.r2'
    StrCmp $2 -1 busy
    System::Call 'kernel32::CloseHandle(p r2)'
    Goto done
  busy:
    Sleep 250
    IntOp $1 $1 - 1
    IntCmp $1 0 0 retry retry
    MessageBox MB_OK|MB_ICONSTOP "Close $0 and run the installer again."
    Abort
  done:
FunctionEnd

Section
  SetOutPath "$INSTDIR"
  StrCpy $0 "spark-desktop.exe"
  Call WaitForExit
  StrCpy $0 "spark.exe"
  Call WaitForExit
  File "..\spark-desktop.exe"
  File "..\spark.exe"
  File "icon.ico"
  CreateShortcut "$SMPROGRAMS\${NAME}.lnk" "$INSTDIR\spark-desktop.exe" "" "$INSTDIR\icon.ico"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayName" "${NAME}"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL}" "DisplayIcon" "$INSTDIR\icon.ico"
  WriteRegStr HKCU "${UNINSTALL}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  Exec '"$INSTDIR\spark-desktop.exe"'
SectionEnd

Section "Uninstall"
  ClearErrors
  Delete "$INSTDIR\spark-desktop.exe"
  Delete "$INSTDIR\spark.exe"
  IfErrors 0 +3
    MessageBox MB_OK|MB_ICONSTOP "Close ${NAME} and any spark commands, then uninstall again."
    Abort
  Delete "$INSTDIR\icon.ico"
  Delete "$INSTDIR\uninstall.exe"
  Delete "$SMPROGRAMS\${NAME}.lnk"
  Delete "$DESKTOP\${NAME}.lnk"
  DeleteRegKey HKCU "${UNINSTALL}"
  RMDir "$INSTDIR"
SectionEnd
