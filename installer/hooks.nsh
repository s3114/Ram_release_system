!include "LogicLib.nsh"

!macro NSIS_HOOK_PREINSTALL
  ; Stop running app/helper instances before replacing executables in $INSTDIR
  nsExec::ExecToStack '"$SYSDIR\taskkill.exe" /F /IM ramrelease-app.exe'
  Pop $0
  Pop $1
  nsExec::ExecToStack '"$SYSDIR\taskkill.exe" /F /IM ramrelease-helper.exe'
  Pop $0
  Pop $1
  Sleep 400
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ; Bundle privileged helper alongside ramrelease-app.exe in Program Files
  SetOutPath "$INSTDIR"
  File "${TAURIDIR}\..\..\target\release\ramrelease-helper.exe"

  ; Initialize %ProgramData%\RamRelease ACLs and register \RamRelease\Helper task
  nsExec::ExecToStack '"$INSTDIR\ramrelease-helper.exe" register-task'
  Pop $0
  Pop $1
  ${If} $0 != 0
    MessageBox MB_ICONEXCLAMATION|MB_OK "特権タスク (RamRelease\Helper) の登録に失敗しました (終了コード: $0)。$\r$\n初回起動時にアプリ内のボタンから登録することもできます。$\r$\n$1"
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ; Stop running app/helper instances before restore/unregistration
  nsExec::ExecToStack '"$SYSDIR\taskkill.exe" /F /IM ramrelease-app.exe'
  Pop $0
  Pop $1
  nsExec::ExecToStack '"$SYSDIR\taskkill.exe" /F /IM ramrelease-helper.exe'
  Pop $0
  Pop $1
  Sleep 400

  ${If} $UpdateMode <> 1
    ; Resolve %ProgramData% (fallback to C:\ProgramData) and prompt for Restore if saved state remains
    ReadEnvStr $R0 "ProgramData"
    ${If} $R0 == ""
      StrCpy $R0 "C:\ProgramData"
    ${EndIf}

    ${If} ${FileExists} "$R0\RamRelease\state-*.json"
      ${If} ${FileExists} "$INSTDIR\ramrelease-helper.exe"
        MessageBox MB_YESNO|MB_ICONQUESTION "最適化の保存状態 (Apply 後の設定) が残っています。$\r$\nアンインストール前に Restore を実行してサービスおよびテレメトリ設定を元に戻しますか？" /SD IDNO IDYES 0 IDNO _ramrelease_skip_restore
          nsExec::ExecToStack '"$INSTDIR\ramrelease-helper.exe" restore'
          Pop $0
          Pop $1
          ${If} $0 != 0
            MessageBox MB_YESNO|MB_ICONEXCLAMATION "Restore に一部失敗またはエラーがありました (終了コード: $0)。$\r$\n詳細は $R0\RamRelease\logs を確認してください。このままアンインストールを続行しますか？" /SD IDYES IDYES _ramrelease_skip_restore IDNO 0
            Abort
          ${EndIf}
        _ramrelease_skip_restore:
      ${Else}
        MessageBox MB_ICONEXCLAMATION|MB_OK "最適化の保存状態 ($R0\RamRelease\state-*.json) が残っていますが、ramrelease-helper.exe が見つかりません。$\r$\nアンインストール後に必要に応じて services.msc 等で状態を確認してください。"
      ${EndIf}
    ${EndIf}

    ; Remove \RamRelease\Helper scheduled task before deleting the helper binary
    ${If} ${FileExists} "$INSTDIR\ramrelease-helper.exe"
      nsExec::ExecToStack '"$INSTDIR\ramrelease-helper.exe" unregister-task'
      Pop $0
      Pop $1
      ${If} $0 != 0
        MessageBox MB_ICONEXCLAMATION|MB_OK "特権タスク (RamRelease\Helper) の削除に失敗しました (終了コード: $0)。$\r$\n必要に応じてタスクスケジューラから \RamRelease\Helper を手動削除してください。$\r$\n$1"
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Clean up bundled helper executable, install dir, and HKCU Run autostart entries
  Delete "$INSTDIR\ramrelease-helper.exe"
  RMDir "$INSTDIR"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "RAM Release"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "ramrelease-app"
!macroend
