# RAM Release (Rust / Tauri v2)

Windows 10 / 11 Pro 向けの常駐型メモリ解放・不要サービス最適化ユーティリティです。
Node.js / PowerShell / localhost HTTP サーバーに依存せず、Rust + Tauri v2 + Win32/COM API で完結しています。

## 主な機能

- **常駐トレイ + オンデマンド UI**: ウィンドウを閉じた状態では WebView2 プロセスを終了し、メイン EXE のみで低メモリ常駐します（実測 WorkingSet 約 13.6 MB）。
- **サービス最適化 (`Apply` / `Restore` / `Status` / `Dry-run`)**:
  - 既定対象: `SysMain`, `WSearch`, `DiagTrack`, `WerSvc`
  - 任意対象（UI で個別チェック時のみ）: `Spooler`, `W32Time`, `FontCache`, `wuauserv`, `Wecsvc`, `DiagSvc`
  - 保護対象（変更禁止）: `RpcSs`, `DcomLaunch`, `BFE`, `Dhcp`, `WinDefend`, `LanmanWorkstation`, `NlaSvc`, `LSM`, `EventLog`
  - 1 回の `Apply` で変更するサービスは最大 15 件に制限し、`Disabled` は `Aggressive` 有効時のみ選択できます。
- **テレメトリ抑制（任意・既定オフ）**:
  - 許可リスト済みの 2 タスク（`\Microsoft\Windows\Application Experience\Microsoft Compatibility Appraiser`、`\Microsoft\Windows\Customer Experience Improvement Program\Consolidator`）と `HKLM\SOFTWARE\Policies\Microsoft\Windows\DataCollection\AllowTelemetry=0` を COM (`ITaskService`) / Win32 Registry API で適用し、`Restore` で元の状態・不在状態まで復元します。
- **メモリ解放**:
  - Working Set trim (`EnumProcesses` + `EmptyWorkingSet`)
  - Standby List purge（`AdjustTokenPrivileges` で `SeProfileSingleProcessPrivilege` を有効化した上で `NtSetSystemInformation(80, 4)` を実行し、`NTSTATUS` を記録）
- **権限分離（UAC は初回 1 回のみ）**:
  - GUI (`ramrelease-app.exe`) は常に標準ユーザー権限で動作します。
  - 特権操作は `ramrelease-helper.exe` に分離し、インストーラー（または初回登録操作）でタスクスケジューラ `\RamRelease\Helper` に登録してオンデマンド実行します。
  - 設定・状態・ログは `%ProgramData%\RamRelease\`（Administrators / SYSTEM 書込、Users 読取専用 ACL）に保存します。

## 構成

- `crates/core/` — 設定・状態・ログ・対象選定・SCM / Memory / COM TaskScheduler / ACL / Registry 制御と単体テスト
- `crates/helper/` — 特権 CLI バイナリ (`apply` | `restore` | `status` | `dryrun` | `save-config` | `register-task` | `unregister-task` | `init-acl`)
- `crates/app/` — Tauri v2 トレイ・UI ブリッジ・単一インスタンス・通知・自動起動設定
- `ui/` — 素の HTML / CSS / JS（`withGlobalTauri: true`、npm / Vite / React 不使用）
- `installer/` — NSIS カスタムフック (`hooks.nsh`)
- `docs/` — 実機検証手順書 (`TEST_PLAN.md`)
- `legacy/` — 旧版 (Node.js + PowerShell、参照専用)

## インストール・利用時の注意（SmartScreen / Defender）

本プロジェクトでビルドされるバイナリ・インストーラー（`setup.exe`）は **未署名** のため、Windows Defender SmartScreen に「Windows によって PC が保護されました」と表示される場合があります。

- 信頼できるローカルビルド / 配布物であることを確認の上、SmartScreen ダイアログで **「詳細情報」→「実行」** をクリックして続行してください。

## 旧版 (`legacy/`) からの移行メモ

1. **旧 `state-default.json` は引き継ぎません**: 旧版が `legacy/` 配下などに保存していた `logs/state-default.json` は使用せず、新版インストール後に初めて実行する `Apply` 時点の状態を復元基準 (`%ProgramData%\RamRelease\state-<profile>.json`) として保存します。
2. **旧版で変更済みのサービスが残っている場合**: 新版へ移行する前に旧版で `Restore` を実行するか、Windows の **`services.msc`**（「サービス」管理コンソール）を開いて、旧版で停止・`Manual`/`Disabled` 化したサービス（例: `SysMain`, `WSearch`, `DiagTrack`, `WerSvc`, `Spooler` など）のスタートアップの種類・実行状態を手動で元に戻してください。
3. **旧版の常駐起動を解除する**: 旧版 (`run.bat` / タスクスケジューラ / スタートアップショートカット等) の自動起動設定がある場合は削除してから新版を導入してください。

## ビルド・開発環境セットアップ (Windows 10 / 11 Pro)

1. **Visual Studio Build Tools 2022**: 「C++ によるデスクトップ開発」ワークロード（Windows SDK 含む）を導入します。
2. **Rust (MSVC)**: `rustup-init.exe` から安定版 (`stable-x86_64-pc-windows-msvc`) を導入し、新しい PowerShell で `rustc --version` を確認します。
3. **WebView2 Runtime**: Windows 11 は標準搭載です。Windows 10 で未導入の場合は、インストーラー実行時にブートストラッパー経由で自動導入されます（開発時は Microsoft Edge WebView2 Evergreen ランタイムを導入してください）。
4. **Tauri CLI**:
   ```powershell
   cargo install tauri-cli --version "^2"
   cargo tauri --version
   ```
5. **NSIS**: 初回の `cargo tauri build` 時に自動取得されます（オフラインやプロキシ環境で取得できない場合は NSIS 公式サイトから導入してください）。

### 品質チェックとインストーラー生成

```powershell
cd C:\dev\git\Ram_release_system

# フォーマット・Lint・テスト
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# NSIS インストーラー (setup.exe) の生成
cd C:\dev\git\Ram_release_system\crates\app
cargo tauri build
```

生成されたインストーラーは `target\release\bundle\nsis\RAM Release_0.1.0_x64-setup.exe` に出力されます。

### よくあるトラブルと対処

- **`link.exe not found` が出る**: Visual Studio Build Tools 2022 の「C++ によるデスクトップ開発」が未導入です。Visual Studio Installer から追加してください。
- **`cargo` または `cargo tauri` が見つからない**: インストール後に新しい PowerShell ウィンドウを開き直してください。
- **Standby Purge で `0xC0000061` が出る**: 管理者権限または `SeProfileSingleProcessPrivilege` が不足しています。インストール済みの `\RamRelease\Helper`（または管理者 PowerShell）経由で実行されているか確認してください。
- **詳細検証手順**: 実機 / VM での検証項目は [docs/TEST_PLAN.md](docs/TEST_PLAN.md) を参照してください。
