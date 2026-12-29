; GhostPerf installer (NSIS).
;
; Build with (after a release build has produced target\release\GhostPerf.exe):
;   makensis /INPUTCHARSET UTF8 /DPRODUCT_VERSION=<version> installer\ghostperf.nsi
; `build.ps1 -Package` does both steps.
;
; Installs per-user under %LocalAppData%\Programs\GhostPerf — no admin
; prompt, consistent with the agent itself running non-elevated. Every
; registry write below is HKCU for the same reason.

!define PRODUCT_NAME "GhostPerf"
!define PRODUCT_PUBLISHER "GhostPerf"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT_NAME}"
; Must match crates/agent_config/src/autostart/format.rs::VALUE_NAME and
; RUN_SUBKEY exactly so toggling "Start with Windows" in the tray or UI
; Settings manages the exact same registry entry this installer creates.
!define RUN_SUBKEY "Software\Microsoft\Windows\CurrentVersion\Run"
!define RUN_VALUE_NAME "GhostPerf"

; Passed in from outside via /DPRODUCT_VERSION=x.y.z (build.ps1 reads it
; from Cargo.toml); defaults to 0.0.0 for a standalone compile-check.
!ifndef PRODUCT_VERSION
  !define PRODUCT_VERSION "0.0.0"
!endif

; Binaries/assets are resolved relative to this script's own directory
; (installer\), not the caller's working directory.
!define REPO_ROOT "${__FILEDIR__}\.."
!define RELEASE_DIR "${REPO_ROOT}\target\release"

Name "${PRODUCT_NAME}"
OutFile "${REPO_ROOT}\dist\GhostPerf-Setup-${PRODUCT_VERSION}.exe"
InstallDir "$LOCALAPPDATA\Programs\GhostPerf"
RequestExecutionLevel user
ShowInstDetails show
ShowUninstDetails show
Unicode true

!include "MUI2.nsh"
!define MUI_ICON "${REPO_ROOT}\assets\icon\ghostperf.ico"
!define MUI_UNICON "${REPO_ROOT}\assets\icon\ghostperf.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\GhostPerf.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Start GhostPerf now"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

Section "Install"
  ; Replacing a running install (including upgrading over a pre-1.0 four-exe
  ; install): force-close so `File` below can overwrite cleanly. Best-effort —
  ; `/IM` on a process that isn't running is a silent no-op, not an error.
  nsExec::Exec 'taskkill /F /IM GhostPerf.exe'
  nsExec::Exec 'taskkill /F /IM ghostperf-tray.exe'
  nsExec::Exec 'taskkill /F /IM ghostperf-agent.exe'
  nsExec::Exec 'taskkill /F /IM ghostperf-ui.exe'
  nsExec::Exec 'taskkill /F /IM ghostperf-overlay.exe'

  ; Clean up legacy pre-1.0 executables if upgrading in place.
  Delete "$INSTDIR\ghostperf-agent.exe"
  Delete "$INSTDIR\ghostperf-tray.exe"
  Delete "$INSTDIR\ghostperf-ui.exe"
  Delete "$INSTDIR\ghostperf-overlay.exe"

  SetOutPath "$INSTDIR"
  File "${RELEASE_DIR}\GhostPerf.exe"

  CreateDirectory "$SMPROGRAMS\${PRODUCT_NAME}"
  CreateShortcut "$SMPROGRAMS\${PRODUCT_NAME}\GhostPerf.lnk" "$INSTDIR\GhostPerf.exe"
  ; Icon index 2 = 3rd embedded icon resource (ID 3 = ghostperf-ui.ico).
  CreateShortcut "$SMPROGRAMS\${PRODUCT_NAME}\GhostPerf Session Viewer.lnk" "$INSTDIR\GhostPerf.exe" "--ui" "$INSTDIR\GhostPerf.exe" 2
  CreateShortcut "$SMPROGRAMS\${PRODUCT_NAME}\Uninstall GhostPerf.lnk" "$INSTDIR\uninstall.exe"

  WriteRegStr HKCU "${RUN_SUBKEY}" "${RUN_VALUE_NAME}" '"$INSTDIR\GhostPerf.exe"'

  WriteUninstaller "$INSTDIR\uninstall.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${PRODUCT_NAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\GhostPerf.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${PRODUCT_VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "Publisher" "${PRODUCT_PUBLISHER}"
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  ; Force-close all GhostPerf roles (tray, agent, UI, overlay) before removing
  ; the executable. Any in-progress recording is recovered as orphaned if the
  ; user later reinstalls.
  nsExec::Exec 'taskkill /F /IM GhostPerf.exe'
  nsExec::Exec 'taskkill /F /IM ghostperf-tray.exe'
  nsExec::Exec 'taskkill /F /IM ghostperf-agent.exe'
  nsExec::Exec 'taskkill /F /IM ghostperf-ui.exe'
  nsExec::Exec 'taskkill /F /IM ghostperf-overlay.exe'

  Delete "$INSTDIR\GhostPerf.exe"
  Delete "$INSTDIR\ghostperf-agent.exe"
  Delete "$INSTDIR\ghostperf-tray.exe"
  Delete "$INSTDIR\ghostperf-ui.exe"
  Delete "$INSTDIR\ghostperf-overlay.exe"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"

  Delete "$SMPROGRAMS\${PRODUCT_NAME}\GhostPerf.lnk"
  Delete "$SMPROGRAMS\${PRODUCT_NAME}\GhostPerf Session Viewer.lnk"
  Delete "$SMPROGRAMS\${PRODUCT_NAME}\Uninstall GhostPerf.lnk"
  RMDir "$SMPROGRAMS\${PRODUCT_NAME}"

  DeleteRegValue HKCU "${RUN_SUBKEY}" "${RUN_VALUE_NAME}"
  DeleteRegKey HKCU "${UNINST_KEY}"

  ; Deliberately not removed: %APPDATA%\GhostPerf (config, database, logs).
  ; Keep strings ASCII so a hand-run makensis without /INPUTCHARSET UTF8 never
  ; mangles punctuation.
  MessageBox MB_OK "GhostPerf has been removed. Your recordings and settings in %APPDATA%\GhostPerf were kept. Delete that folder by hand if you don't want them."
SectionEnd
