use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::controller::ControllerResult;
use crate::error::{AppError, Result};
use crate::paths::{write_atomic, AppPaths};

/// Fixed allowlisted CLI commands accepted by `ramrelease-helper.exe`.
/// No arbitrary paths, service names, or flags are permitted.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum HelperCommand {
    Apply,
    Restore,
    Status,
    DryRun,
    SaveConfig,
    RegisterTask,
    UnregisterTask,
    InitAcl,
}

impl HelperCommand {
    /// Parses a single CLI argument strictly against the fixed command enum.
    pub fn parse(arg: &str) -> Result<Self> {
        match arg {
            "apply" => Ok(Self::Apply),
            "restore" => Ok(Self::Restore),
            "status" => Ok(Self::Status),
            "dryrun" => Ok(Self::DryRun),
            "save-config" => Ok(Self::SaveConfig),
            "register-task" => Ok(Self::RegisterTask),
            "unregister-task" => Ok(Self::UnregisterTask),
            "init-acl" => Ok(Self::InitAcl),
            _ => Err(AppError::Validation(format!(
                "許可されていないヘルパーコマンドです: {arg}"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Apply => "apply",
            Self::Restore => "restore",
            Self::Status => "status",
            Self::DryRun => "dryrun",
            Self::SaveConfig => "save-config",
            Self::RegisterTask => "register-task",
            Self::UnregisterTask => "unregister-task",
            Self::InitAcl => "init-acl",
        }
    }

    /// Commands that may be invoked via the scheduled task `IRegisteredTask::RunEx` by the unprivileged app.
    pub fn is_scheduled_runtime_command(self) -> bool {
        matches!(
            self,
            Self::Apply | Self::Restore | Self::Status | Self::DryRun | Self::SaveConfig
        )
    }
}

/// Validates CLI args (`argv[1..]`): must contain exactly 1 fixed enum command.
pub fn parse_helper_cli_args<I, S>(args: I) -> Result<HelperCommand>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut iter = args.into_iter();
    let first = iter.next().ok_or_else(|| {
        AppError::Validation(
            "コマンドが指定されていません (apply|restore|status|dryrun|save-config|register-task|unregister-task|init-acl)。".to_string(),
        )
    })?;
    if iter.next().is_some() {
        return Err(AppError::Validation(
            "引数は1つの固定コマンドのみ許可されています。".to_string(),
        ));
    }
    HelperCommand::parse(first.as_ref())
}

/// Writes a `ControllerResult` atomically to `%ProgramData%\RamRelease\last-result.json`.
pub fn write_last_result(paths: &AppPaths, result: &ControllerResult) -> Result<()> {
    let mut json = serde_json::to_string_pretty(result)
        .map_err(|e| AppError::json("実行結果のシリアライズに失敗しました", e))?;
    json.push('\n');
    write_atomic(&paths.last_result_path(), json.as_bytes())
}

/// Reads `%ProgramData%\RamRelease\last-result.json` if present.
pub fn read_last_result(paths: &AppPaths) -> Result<Option<ControllerResult>> {
    let path = paths.last_result_path();
    let raw = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(AppError::io(
                format!("実行結果ファイルを読み込めませんでした: {}", path.display()),
                err,
            ))
        }
    };
    let parsed: ControllerResult = serde_json::from_str(raw.trim().trim_start_matches('\u{feff}'))
        .map_err(|e| {
            AppError::json(
                format!("実行結果ファイルの解析に失敗しました: {}", path.display()),
                e,
            )
        })?;
    Ok(Some(parsed))
}

/// Writes a staged `Config` JSON to `%LOCALAPPDATA%\RamRelease\pending-config.json` from the unprivileged UI.
pub fn write_pending_config(path: &Path, config: &Config) -> Result<Config> {
    let normalized = config.clone().normalize();
    let mut json = serde_json::to_string_pretty(&normalized)
        .map_err(|e| AppError::json("保留設定のシリアライズに失敗しました", e))?;
    json.push('\n');
    write_atomic(path, json.as_bytes())?;
    Ok(normalized)
}

/// Reads and normalizes `%LOCALAPPDATA%\RamRelease\pending-config.json`, then deletes it after consuming.
pub fn consume_pending_config(path: &Path) -> Result<Config> {
    let raw = fs::read_to_string(path).map_err(|e| {
        AppError::io(
            format!("保留設定ファイルを読み込めませんでした: {}", path.display()),
            e,
        )
    })?;
    let parsed: Config =
        serde_json::from_str(raw.trim().trim_start_matches('\u{feff}')).map_err(|e| {
            AppError::json(
                format!("保留設定ファイルの解析に失敗しました: {}", path.display()),
                e,
            )
        })?;
    let normalized = parsed.normalize();
    let _ = fs::remove_file(path);
    Ok(normalized)
}
