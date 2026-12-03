# RAM Release 実機テスト手順書（VM 推奨）

本書は、自動テスト（モック中心の単体・結合テスト）ではカバーできない **OS 特権・タスクスケジューラ・SCM・Standby List Purge・NSIS インストーラー・WebView2 UI** の実機検証を行うための手順書です。
サービス設定とレジストリを変更するため、**テスト専用の仮想マシン（スナップショット復元可能）** での実施を推奨します。

---

## 1. 事前ビルド・品質ゲート確認

リポジトリ直下で新しい PowerShell を開き、以下がすべて成功することを確認します。

```powershell
cd C:\dev\git\Ram_release_system
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cd C:\dev\git\Ram_release_system\crates\app
cargo tauri build
```

- 期待結果:
  - `cargo test --workspace` が全件 PASS。
  - `target\release\bundle\nsis\RAM Release_0.1.0_x64-setup.exe` が生成されること。

---

## 2. インストールとセキュリティ・ACL 確認

1. `target\release\bundle\nsis\RAM Release_0.1.0_x64-setup.exe` を実行し、UAC プロンプトを許可してインストールします（SmartScreen 警告が出た場合は「詳細情報 → 実行」）。
2. PowerShell で配置先と ACL・タスク登録を確認します:
   ```powershell
   Test-Path "C:\Program Files\RAM Release\ramrelease-app.exe"
   Test-Path "C:\Program Files\RAM Release\ramrelease-helper.exe"
   Get-ScheduledTask -TaskPath "\RamRelease\" -TaskName "Helper" | Format-List TaskName,State,Principal
   icacls "C:\ProgramData\RamRelease"
   ```
- 期待結果:
  - `ramrelease-app.exe` と `ramrelease-helper.exe` が両方 `C:\Program Files\RAM Release\` に存在する。
  - `\RamRelease\Helper` が `Highest` 実行レベル・トリガーなし（オンデマンド）で登録されている。
  - `C:\ProgramData\RamRelease` に `SYSTEM:(F)`, `BUILTIN\Administrators:(F)`, `BUILTIN\Users:(RX)` が設定され、一般ユーザーによる書き込みが不可であること。

---

## 3. 常駐・トレイ・単一インスタンス・自動起動・アイドルメモリ確認

1. スタートメニューまたは `C:\Program Files\RAM Release\ramrelease-app.exe` からアプリを起動します。
2. 起動直後（ウィンドウを開いていない状態）で 5 秒待ち、別 PowerShell から常駐メモリと特権状態を確認します:
   ```powershell
   Get-Process ramrelease-app | Select-Object ProcessName,@{n='WorkingSetMB';e={[math]::Round($_.WorkingSet64/1MB,2)}},@{n='PrivateMB';e={[math]::Round($_.PrivateMemorySize64/1MB,2)}}
   Get-CimInstance Win32_Process -Filter "Name='msedgewebview2.exe'" | Measure-Object | Select-Object Count
   ```
   - 期待結果:
     - `ramrelease-app` の WorkingSet が **約 25 MB 以下**。
     - ウィンドウを閉じた状態では `ramrelease-app` 起因の `msedgewebview2.exe` 子プロセスが存在しない。
     - GUI プロセスは管理者権限（UAC 昇格）で動いていないこと。
3. トレイアイコンを左クリック（または右クリック → `開く`）し、ウィンドウが表示されることを確認します。
4. ウィンドウが開いている状態または閉じた状態で、再度 `ramrelease-app.exe` を起動します。
   - 期待結果: 新しいプロセスは増えず、既存インスタンスのウィンドウが前面に表示されること。
5. `設定・状態` タブで「Windows サインイン時に自動起動」をオンにし、レジストリを確認します（確認後はオフに戻せます）:
   ```powershell
   Get-ItemProperty "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
   ```

---

## 4. Dry-run・サービス対象選定・禁止リスト確認

1. `設定・状態` タブですべてのチェックをデフォルト（`Aggressive` オフ、任意サービスすべてオフ）のまま `Dry-run` をクリックします。
   - 期待結果: `SysMain`, `WSearch`, `DiagTrack`, `WerSvc` の 4 件のみが評価され、`wuauserv` 等が含まれないこと。
2. `Aggressive` をオンにし、任意サービスのチェックがオフの状態で再度 `Dry-run` をクリックします。
   - 期待結果: `wuauserv`, `Wecsvc`, `DiagSvc` が自動追加されないこと（明示チェック時のみ対象）。
3. 禁止サービス（`RpcSs`, `DcomLaunch`, `BFE`, `Dhcp`, `WinDefend`, `LanmanWorkstation`, `NlaSvc`, `LSM`, `EventLog`）がいずれの設定でも変更対象に現れないことを確認します。

---

## 5. Apply → Restore 往復テスト（中核動作検証）

### 5.1 事前スナップショットの記録

管理者 PowerShell で現在のサービス・テレメトリ状態を控えます:

```powershell
Get-Service SysMain,WSearch,DiagTrack,WerSvc | Select-Object Name,Status,StartType
Get-ScheduledTask -TaskPath "\Microsoft\Windows\Application Experience\" -TaskName "Microsoft Compatibility Appraiser" | Select-Object TaskName,State
Get-ScheduledTask -TaskPath "\Microsoft\Windows\Customer Experience Improvement Program\" -TaskName "Consolidator" | Select-Object TaskName,State
Get-ItemProperty "HKLM:\SOFTWARE\Policies\Microsoft\Windows\DataCollection" -Name AllowTelemetry -ErrorAction SilentlyContinue
```

### 5.2 Apply 実行（テレメトリ抑制オフ → オンの 2 回実行で非上書きも確認）

1. 初回 `Apply`（デフォルト設定、`purgeStandby=ON`、`enableTelemetryTweak=OFF`）を UI（またはトレイ右クリック → `Apply`）から実行します。
   - 期待結果:
     - **UAC ダイアログが一度も出ない**こと。
     - 完了通知（トースト）が表示されること。
     - UI のホーム画面で Standby Purge が **成功 (`0x00000000`)** となり、`0xC0000061` が出ないこと。
     - `C:\ProgramData\RamRelease\state-default.json` が作成され、変更前サービス状態が保存されていること。
2. 設定で `テレメトリ抑制` をオンにし、`Apply` を **2 回目** 実行します。
   - 期待結果:
     - 既に `state-default.json` に保存されているサービスの **元の `startType` / `wasRunning` が上書きされていない**こと。
     - テレメトリ 2 タスクが `Disabled`、`AllowTelemetry` が `0` に設定され、元の値が `state-default.json` に追記されること。

### 5.3 Restore 実行と完全復元確認

1. UI（またはトレイ右クリック → `Restore`）から `Restore` を実行します。
2. 上記 5.1 の PowerShell コマンドを再実行し、すべての対象サービス・テレメトリタスク・`AllowTelemetry`（元々無ければ値削除）が 5.1 の状態へ戻っていることを確認します。
3. `Test-Path "C:\ProgramData\RamRelease\state-default.json"` が `False`（全復元完了により自動削除）になっていることを確認します。
4. `C:\ProgramData\RamRelease\logs\controller-YYYYMMDD.log` および `.jsonl` に上記操作と `0x00000000` の記録が出力され、UI の `ログ` タブに表示されることを確認します。

---

## 6. アンインストール時の Restore 案内とクリーンアップ確認

1. 再度 `Apply` を実行し、`C:\ProgramData\RamRelease\state-default.json` が存在する状態にします。
2. トレイまたはウィンドウから操作した状態で、「Windows 設定 → アプリ → インストールされているアプリ → RAM Release → アンインストール」を実行します。
   - 期待結果:
     - 実行中プロセスが自動停止されること。
     - 「最適化の保存状態が残っています。アンインストール前に Restore を実行しますか？」ダイアログが表示され、「はい」で自動復元されること。
     - アンインストール完了後、以下がすべて削除されていること:
       ```powershell
       Test-Path "C:\Program Files\RAM Release"
       Get-ScheduledTask -TaskPath "\RamRelease\" -TaskName "Helper" -ErrorAction SilentlyContinue
       ```
