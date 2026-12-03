#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use ramrelease_core::{
    apply_program_data_acl, consume_pending_config, is_secure_helper_location,
    parse_helper_cli_args, run_apply, run_restore, run_status_or_dry_run, write_last_result,
    AppError, AppPaths, Config, ControllerResult, HelperCommand, HelperTaskClient, LogLevel,
    Logger, OperationMode, PrivilegeProbe, Result, Win32HelperTaskClient, Win32MemoryCleaner,
    Win32MemoryReader, Win32PrivilegeProbe, Win32ServiceManager, Win32TelemetryManager,
};
use serde::Serialize;
use serde_json::json;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HelperAdminResponse {
    ok: bool,
    command: String,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    config: Option<Config>,
}

fn ensure_elevated() -> Result<()> {
    if Win32PrivilegeProbe.is_elevated()? {
        Ok(())
    } else {
        Err(AppError::Validation(
            "管理者権限が必要です。タスクスケジューラ経由または管理者として実行してください。"
                .to_string(),
        ))
    }
}

fn ensure_program_data_with_acl(paths: &AppPaths) -> Result<()> {
    paths.ensure_dirs()?;
    apply_program_data_acl(paths.base_dir())?;
    Ok(())
}

fn print_json<T: Serialize>(value: &T) {
    if let Ok(json_str) = serde_json::to_string_pretty(value) {
        println!("{json_str}");
    }
}

fn run_command(cmd: HelperCommand, paths: &AppPaths) -> Result<i32> {
    let logger = Logger::new(paths.logs_dir());

    match cmd {
        HelperCommand::Status | HelperCommand::DryRun => {
            let mode = if cmd == HelperCommand::Status {
                OperationMode::Status
            } else {
                OperationMode::DryRun
            };
            let config = Config::load(paths)?;
            let res = run_status_or_dry_run(
                mode,
                &config,
                &Win32ServiceManager,
                &Win32MemoryReader,
                &Win32PrivilegeProbe,
                &logger,
            )?;
            let _ = write_last_result(paths, &res);
            print_json(&res);
            Ok(i32::from(!res.ok))
        }
        HelperCommand::Apply => {
            ensure_elevated()?;
            ensure_program_data_with_acl(paths)?;
            let config = Config::load(paths)?;
            let res = run_apply(
                &config,
                paths,
                &Win32ServiceManager,
                &Win32TelemetryManager,
                &Win32MemoryReader,
                &Win32MemoryCleaner,
                &Win32PrivilegeProbe,
                &logger,
            )?;
            write_last_result(paths, &res)?;
            print_json(&res);
            Ok(i32::from(!res.ok))
        }
        HelperCommand::Restore => {
            ensure_elevated()?;
            ensure_program_data_with_acl(paths)?;
            let config = Config::load(paths)?;
            let res = run_restore(
                &config,
                paths,
                &Win32ServiceManager,
                &Win32TelemetryManager,
                &Win32MemoryReader,
                &Win32PrivilegeProbe,
                &logger,
            )?;
            write_last_result(paths, &res)?;
            print_json(&res);
            Ok(i32::from(!res.ok))
        }
        HelperCommand::SaveConfig => {
            ensure_elevated()?;
            ensure_program_data_with_acl(paths)?;
            let pending_path = AppPaths::default_pending_config_path()?;
            let incoming = consume_pending_config(&pending_path)?;
            let saved = incoming.save(paths)?;
            let _ = logger.write(
                LogLevel::Info,
                "config saved via helper",
                json!({ "profileName": saved.profile_name }),
            );
            print_json(&HelperAdminResponse {
                ok: true,
                command: cmd.as_str().to_string(),
                message: "設定を保存しました。".to_string(),
                warning: None,
                config: Some(saved),
            });
            Ok(0)
        }
        HelperCommand::InitAcl => {
            ensure_elevated()?;
            ensure_program_data_with_acl(paths)?;
            let _ = logger.write(
                LogLevel::Info,
                "program data acl initialized",
                json!({ "path": paths.base_dir().display().to_string() }),
            );
            print_json(&HelperAdminResponse {
                ok: true,
                command: cmd.as_str().to_string(),
                message: "データディレクトリの ACL を設定しました。".to_string(),
                warning: None,
                config: None,
            });
            Ok(0)
        }
        HelperCommand::RegisterTask => {
            ensure_elevated()?;
            ensure_program_data_with_acl(paths)?;
            let exe_path = std::env::current_exe()
                .map_err(|e| AppError::io("実行ファイルパスを取得できませんでした", e))?;
            let warning = if !is_secure_helper_location(&exe_path) {
                let msg = format!(
                    "セキュリティ警告: helper が管理者保護フォルダ外 ({}) にあります。配布時は Program Files へ配置してください。",
                    exe_path.display()
                );
                let _ = logger.write(
                    LogLevel::Warn,
                    "helper registered from non-program-files location",
                    json!({ "exePath": exe_path.display().to_string() }),
                );
                Some(msg)
            } else {
                None
            };

            Win32HelperTaskClient.register_helper_task(&exe_path)?;
            let _ = logger.write(
                LogLevel::Info,
                "helper scheduled task registered",
                json!({ "exePath": exe_path.display().to_string() }),
            );
            print_json(&HelperAdminResponse {
                ok: true,
                command: cmd.as_str().to_string(),
                message: "タスクスケジューラに RamRelease\\Helper を登録しました。".to_string(),
                warning,
                config: None,
            });
            Ok(0)
        }
        HelperCommand::UnregisterTask => {
            ensure_elevated()?;
            Win32HelperTaskClient.unregister_helper_task()?;
            let _ = logger.write(
                LogLevel::Info,
                "helper scheduled task unregistered",
                json!({}),
            );
            print_json(&HelperAdminResponse {
                ok: true,
                command: cmd.as_str().to_string(),
                message: "タスクスケジューラから RamRelease\\Helper を削除しました。".to_string(),
                warning: None,
                config: None,
            });
            Ok(0)
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = match parse_helper_cli_args(args) {
        Ok(c) => c,
        Err(err) => {
            let payload = json!({
                "ok": false,
                "error": err.user_message(),
            });
            eprintln!("{payload}");
            std::process::exit(2);
        }
    };

    let paths = AppPaths::from_program_data();
    match run_command(cmd, &paths) {
        Ok(code) => std::process::exit(code),
        Err(err) => {
            let logger = Logger::new(paths.logs_dir());
            let _ = logger.write(
                LogLevel::Error,
                "helper command failed",
                json!({ "command": cmd.as_str(), "error": err.user_message() }),
            );
            let err_result = ControllerResult {
                ok: false,
                error: err.user_message(),
                mode: match cmd {
                    HelperCommand::Apply => OperationMode::Apply,
                    HelperCommand::Restore => OperationMode::Restore,
                    HelperCommand::DryRun => OperationMode::DryRun,
                    _ => OperationMode::Status,
                },
                profile_name: "default".to_string(),
                timestamp: ramrelease_core::logging::now_rfc3339(),
                admin: Win32PrivilegeProbe.is_elevated().unwrap_or(false),
                services: Vec::new(),
                warnings: vec![err.user_message()],
                memory: None,
                summary: format!("{} failed.", cmd.as_str()),
                message: String::new(),
            };
            if matches!(
                cmd,
                HelperCommand::Apply
                    | HelperCommand::Restore
                    | HelperCommand::Status
                    | HelperCommand::DryRun
            ) {
                let _ = write_last_result(&paths, &err_result);
            }
            print_json(&err_result);
            std::process::exit(1);
        }
    }
}
