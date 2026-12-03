use std::path::PathBuf;
use std::time::Duration;

use ramrelease_core::{
    read_last_result, run_status_or_dry_run, write_pending_config, AppError, AppPaths, Config,
    ControllerResult, HelperCommand, HelperTaskClient, LogEntry, Logger, MemoryReader,
    MemorySnapshot, OperationMode, Result, StateStore, Win32HelperTaskClient, Win32MemoryReader,
    Win32PrivilegeProbe, Win32ServiceManager,
};
use serde::Serialize;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

const HELPER_EXE_NAME: &str = "ramrelease-helper.exe";
const HELPER_RUN_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapData {
    pub config: Config,
    pub helper_registered: bool,
    pub has_pending_restore: bool,
    pub memory: MemorySnapshot,
    pub last_result: Option<ControllerResult>,
    pub logs: Vec<LogEntry>,
}

/// Locates `ramrelease-helper.exe` alongside the main app executable.
pub fn find_helper_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe()
        .map_err(|e| AppError::io("実行ファイルパスを取得できませんでした", e))?;
    let dir = exe.parent().ok_or_else(|| {
        AppError::State("実行ファイルの親ディレクトリを取得できませんでした。".to_string())
    })?;
    let candidate = dir.join(HELPER_EXE_NAME);
    if !candidate.exists() {
        return Err(AppError::State(format!(
            "ヘルパー実行ファイルが見つかりません: {}",
            candidate.display()
        )));
    }
    Ok(candidate)
}

/// Returns `true` if `\RamRelease\Helper` is registered in Task Scheduler.
pub fn is_helper_registered() -> bool {
    Win32HelperTaskClient.is_registered().unwrap_or(false)
}

/// Triggers a single UAC elevation of `ramrelease-helper.exe register-task` to register
/// `\RamRelease\Helper` and initialize `%ProgramData%\RamRelease` ACLs.
pub fn register_helper_with_uac() -> Result<()> {
    let helper_exe = find_helper_exe()?;
    let exe_w = to_wide(&helper_exe.to_string_lossy());
    let verb_w = to_wide("runas");
    let params_w = to_wide(HelperCommand::RegisterTask.as_str());

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb_w.as_ptr()),
        lpFile: PCWSTR(exe_w.as_ptr()),
        lpParameters: PCWSTR(params_w.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };

    // SAFETY: `sei` is properly sized and all `PCWSTR` pointers remain valid across `ShellExecuteExW`.
    unsafe {
        ShellExecuteExW(&mut sei).map_err(|err| AppError::Win32 {
            operation: "ShellExecuteExW(runas, register-task)".to_string(),
            code: err.code().0 as u32,
            message: err.message(),
        })?;
    }

    if !sei.hProcess.is_invalid() {
        // SAFETY: `sei.hProcess` is a valid process handle owned by us due to `SEE_MASK_NOCLOSEPROCESS`.
        unsafe {
            let wait = WaitForSingleObject(sei.hProcess, INFINITE);
            let _ = CloseHandle(sei.hProcess);
            if wait != WAIT_OBJECT_0 {
                return Err(AppError::State(
                    "ヘルパー登録プロセスの待機に失敗しました。".to_string(),
                ));
            }
        }
    }

    if !Win32HelperTaskClient.is_registered()? {
        return Err(AppError::State(
            "タスクスケジューラへの RamRelease\\Helper 登録が完了しませんでした。".to_string(),
        ));
    }
    Ok(())
}

fn ensure_helper_registered() -> Result<()> {
    if !Win32HelperTaskClient.is_registered()? {
        register_helper_with_uac()?;
    }
    Ok(())
}

/// Runs a privileged helper command (`apply`, `restore`, `status`, `dryrun`, `save-config`)
/// via Task Scheduler without UAC (registering once via UAC only if not yet registered).
pub fn invoke_helper_command(command: HelperCommand) -> Result<i32> {
    ensure_helper_registered()?;
    Win32HelperTaskClient.run_helper_and_wait(command, HELPER_RUN_TIMEOUT)
}

/// Saves configuration via the privileged helper (so `%ProgramData%\RamRelease\config.json`
/// stays admin-write-only).
pub fn save_config_via_helper(config: &Config) -> Result<Config> {
    let pending_path = AppPaths::default_pending_config_path()?;
    let normalized = write_pending_config(&pending_path, config)?;
    let exit_code = invoke_helper_command(HelperCommand::SaveConfig)?;
    if exit_code != 0 {
        return Err(AppError::State(format!(
            "設定保存ヘルパーが終了コード {exit_code} で失敗しました。"
        )));
    }
    let paths = AppPaths::from_program_data();
    Config::load(&paths).map(|loaded| {
        if loaded == normalized {
            loaded
        } else {
            loaded.normalize()
        }
    })
}

/// Runs `apply` or `restore` through the registered Task Scheduler helper and returns `ControllerResult`.
pub fn run_privileged_controller(command: HelperCommand) -> Result<ControllerResult> {
    let exit_code = invoke_helper_command(command)?;
    let paths = AppPaths::from_program_data();
    match read_last_result(&paths)? {
        Some(res) => Ok(res),
        None => Err(AppError::State(format!(
            "ヘルパー実行結果ファイルが見つかりませんでした (exit_code={exit_code})。"
        ))),
    }
}

/// Evaluates `Status` or `DryRun`. Uses the registered helper when available so official logs
/// are updated; falls back to in-process read-only evaluation on first launch before task registration.
pub fn run_readonly_evaluation(mode: OperationMode) -> Result<ControllerResult> {
    let cmd = match mode {
        OperationMode::DryRun => HelperCommand::DryRun,
        _ => HelperCommand::Status,
    };

    if is_helper_registered() {
        let _exit_code = Win32HelperTaskClient.run_helper_and_wait(cmd, HELPER_RUN_TIMEOUT)?;
        let paths = AppPaths::from_program_data();
        if let Some(res) = read_last_result(&paths)? {
            return Ok(res);
        }
    }

    let paths = AppPaths::from_program_data();
    let config = Config::load(&paths)?;
    let fallback_logs = fallback_log_dir();
    let logger = Logger::new(fallback_logs);
    run_status_or_dry_run(
        mode,
        &config,
        &Win32ServiceManager,
        &Win32MemoryReader,
        &Win32PrivilegeProbe,
        &logger,
    )
}

/// Loads initial UI state, recent logs (up to 2000), and memory snapshot.
pub fn load_bootstrap(autostart_enabled: bool) -> Result<BootstrapData> {
    let paths = AppPaths::from_program_data();
    let mut config = Config::load(&paths)?;
    config.autostart = autostart_enabled;

    let helper_registered = is_helper_registered();
    let has_pending_restore = StateStore::load(&paths, &config.profile_name)
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    let memory = Win32MemoryReader.snapshot()?;
    let last_result = read_last_result(&paths).unwrap_or(None);
    let logs = load_combined_logs(&paths)?;

    Ok(BootstrapData {
        config,
        helper_registered,
        has_pending_restore,
        memory,
        last_result,
        logs,
    })
}

/// Reads up to 2000 recent controller logs from `%ProgramData%\RamRelease\logs` (or fallback local dir).
pub fn load_combined_logs(paths: &AppPaths) -> Result<Vec<LogEntry>> {
    let primary = Logger::new(paths.logs_dir()).read_recent(2000)?;
    if !primary.is_empty() {
        return Ok(primary);
    }
    Logger::new(fallback_log_dir()).read_recent(2000)
}

fn fallback_log_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("RamRelease")
        .join("logs")
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
