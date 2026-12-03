use std::mem::ManuallyDrop;
use std::path::Path;
use std::time::{Duration, Instant};

use windows::core::{Interface, BSTR};
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, VARIANT_BOOL};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, IRegisteredTask, ITaskFolder, ITaskService, TaskScheduler, TASK_ACTION_EXEC,
    TASK_CREATE_OR_UPDATE, TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_HIGHEST, TASK_STATE_RUNNING,
};
use windows::Win32::System::Variant::{
    VariantClear, VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BSTR,
};

use crate::error::{AppError, Result};
use crate::helper_protocol::HelperCommand;

pub const HELPER_TASK_FOLDER: &str = r"\RamRelease";
pub const HELPER_TASK_NAME: &str = "Helper";
pub const HELPER_TASK_FULL_PATH: &str = r"\RamRelease\Helper";

/// Abstraction over Task Scheduler registration and on-demand privileged helper invocation.
pub trait HelperTaskClient {
    fn is_registered(&self) -> Result<bool>;
    fn register_helper_task(&self, helper_exe_path: &Path) -> Result<()>;
    fn unregister_helper_task(&self) -> Result<()>;
    fn run_helper_and_wait(&self, command: HelperCommand, timeout: Duration) -> Result<i32>;
}

/// Live Windows Task Scheduler COM client (`ITaskService`).
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32HelperTaskClient;

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Result<Self> {
        // SAFETY: Initializes COM on the calling thread; handles `RPC_E_CHANGED_MODE` if already STA.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(AppError::TaskScheduler {
                operation: "CoInitializeEx".to_string(),
                hresult: hr.0,
                message: windows::core::Error::from_hresult(hr).message(),
            })
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Paired with `CoInitializeEx` on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct BstrVariant(VARIANT);

impl BstrVariant {
    fn new(value: &str) -> Self {
        let v = VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                    vt: VT_BSTR,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: VARIANT_0_0_0 {
                        bstrVal: ManuallyDrop::new(BSTR::from(value)),
                    },
                }),
            },
        };
        Self(v)
    }
}

impl Drop for BstrVariant {
    fn drop(&mut self) {
        // SAFETY: `self.0` was initialized as a valid `VT_BSTR` VARIANT.
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}

fn with_com_apartment<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    let com = ComGuard::init()?;
    let result = f();
    drop(com);
    result
}

impl HelperTaskClient for Win32HelperTaskClient {
    fn is_registered(&self) -> Result<bool> {
        with_com_apartment(|| {
            let service = connect_task_service()?;
            let res = get_registered_task(&service);
            match res {
                Ok(task) => {
                    drop(task);
                    Ok(true)
                }
                Err(AppError::TaskScheduler { hresult, .. }) if is_not_found_hresult(hresult) => {
                    Ok(false)
                }
                Err(err) => Err(err),
            }
        })
    }

    fn register_helper_task(&self, helper_exe_path: &Path) -> Result<()> {
        if !helper_exe_path.exists() {
            return Err(AppError::Validation(format!(
                "ヘルパー実行ファイルが存在しません: {}",
                helper_exe_path.display()
            )));
        }

        with_com_apartment(|| {
            let service = connect_task_service()?;

            let root = get_folder(&service, r"\")?;
            let folder = match get_folder(&service, HELPER_TASK_FOLDER) {
                Ok(existing) => existing,
                Err(AppError::TaskScheduler { hresult, .. }) if is_not_found_hresult(hresult) => {
                    let empty = VARIANT::default();
                    let folder_bstr = BSTR::from("RamRelease");
                    // SAFETY: `root` is the root `ITaskFolder` and creates `\RamRelease` subfolder.
                    unsafe { root.CreateFolder(&folder_bstr, &empty) }
                        .map_err(|err| task_err("ITaskFolder::CreateFolder(RamRelease)", err))?
                }
                Err(err) => return Err(err),
            };

            // SAFETY: Creates a blank `ITaskDefinition` with no triggers (on-demand only).
            let definition = unsafe { service.NewTask(0) }
                .map_err(|err| task_err("ITaskService::NewTask", err))?;

            let principal = unsafe { definition.Principal() }
                .map_err(|err| task_err("ITaskDefinition::Principal", err))?;
            unsafe { principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN) }
                .map_err(|err| task_err("IPrincipal::SetLogonType", err))?;
            unsafe { principal.SetRunLevel(TASK_RUNLEVEL_HIGHEST) }
                .map_err(|err| task_err("IPrincipal::SetRunLevel", err))?;

            let settings = unsafe { definition.Settings() }
                .map_err(|err| task_err("ITaskDefinition::Settings", err))?;
            unsafe { settings.SetAllowDemandStart(VARIANT_BOOL::from(true)) }
                .map_err(|err| task_err("ITaskSettings::SetAllowDemandStart", err))?;
            unsafe { settings.SetDisallowStartIfOnBatteries(VARIANT_BOOL::from(false)) }
                .map_err(|err| task_err("ITaskSettings::SetDisallowStartIfOnBatteries", err))?;
            unsafe { settings.SetStopIfGoingOnBatteries(VARIANT_BOOL::from(false)) }
                .map_err(|err| task_err("ITaskSettings::SetStopIfGoingOnBatteries", err))?;
            unsafe { settings.SetExecutionTimeLimit(&BSTR::from("PT10M")) }
                .map_err(|err| task_err("ITaskSettings::SetExecutionTimeLimit", err))?;

            let actions = unsafe { definition.Actions() }
                .map_err(|err| task_err("ITaskDefinition::Actions", err))?;
            let action = unsafe { actions.Create(TASK_ACTION_EXEC) }
                .map_err(|err| task_err("IActionCollection::Create", err))?;
            let exec_action: IExecAction = action
                .cast()
                .map_err(|err| task_err("IAction::cast<IExecAction>", err))?;

            let exe_str = helper_exe_path.to_string_lossy();
            unsafe { exec_action.SetPath(&BSTR::from(exe_str.as_ref())) }
                .map_err(|err| task_err("IExecAction::SetPath", err))?;
            unsafe { exec_action.SetArguments(&BSTR::from("$(Arg0)")) }
                .map_err(|err| task_err("IExecAction::SetArguments", err))?;

            let empty = VARIANT::default();
            // SAFETY: Registers `\RamRelease\Helper` with `TASK_CREATE_OR_UPDATE` and highest privileges.
            unsafe {
                folder.RegisterTaskDefinition(
                    &BSTR::from(HELPER_TASK_NAME),
                    &definition,
                    TASK_CREATE_OR_UPDATE.0,
                    &empty,
                    &empty,
                    TASK_LOGON_INTERACTIVE_TOKEN,
                    &empty,
                )
            }
            .map_err(|err| task_err("ITaskFolder::RegisterTaskDefinition(Helper)", err))?;

            Ok(())
        })
    }

    fn unregister_helper_task(&self) -> Result<()> {
        with_com_apartment(|| {
            let service = connect_task_service()?;

            if let Ok(folder) = get_folder(&service, HELPER_TASK_FOLDER) {
                match unsafe { folder.DeleteTask(&BSTR::from(HELPER_TASK_NAME), 0) } {
                    Ok(()) => {}
                    Err(err) if is_not_found_hresult(err.code().0) => {}
                    Err(err) => return Err(task_err("ITaskFolder::DeleteTask(Helper)", err)),
                }
            }

            if let Ok(root) = get_folder(&service, r"\") {
                let _ = unsafe { root.DeleteFolder(&BSTR::from("RamRelease"), 0) };
            }

            Ok(())
        })
    }

    fn run_helper_and_wait(&self, command: HelperCommand, timeout: Duration) -> Result<i32> {
        if !command.is_scheduled_runtime_command() {
            return Err(AppError::Validation(format!(
                "コマンド `{}` はスケジュールタスク経由の実行対象外です。",
                command.as_str()
            )));
        }

        with_com_apartment(|| {
            let service = connect_task_service()?;
            let task = get_registered_task(&service)?;
            let arg_variant = BstrVariant::new(command.as_str());

            // SAFETY: Passes only fixed allowlisted `HelperCommand` string via `RunEx` (`$(Arg0)`).
            let running =
                unsafe { task.RunEx(&arg_variant.0, 0, 0, &BSTR::new()) }.map_err(|err| {
                    task_err(
                        &format!("IRegisteredTask::RunEx({})", command.as_str()),
                        err,
                    )
                })?;

            let deadline = Instant::now() + timeout;
            loop {
                let state = unsafe { running.State() };
                match state {
                    Ok(s) if s == TASK_STATE_RUNNING => {
                        if Instant::now() >= deadline {
                            return Err(AppError::TaskScheduler {
                                operation: format!("WaitForHelperTask({})", command.as_str()),
                                hresult: -2147023436, // ERROR_TIMEOUT HRESULT
                                message: "特権ヘルパータスクの実行がタイムアウトしました。"
                                    .to_string(),
                            });
                        }
                        std::thread::sleep(Duration::from_millis(150));
                    }
                    Ok(_) => break,
                    Err(_) => {
                        // Once finished, the `IRunningTask` instance may no longer be active; fall back to `IRegisteredTask::State`.
                        let reg_state = unsafe { task.State() }
                            .map_err(|err| task_err("IRegisteredTask::State", err))?;
                        if reg_state != TASK_STATE_RUNNING {
                            break;
                        }
                        if Instant::now() >= deadline {
                            return Err(AppError::TaskScheduler {
                                operation: format!("WaitForHelperTask({})", command.as_str()),
                                hresult: -2147023436,
                                message: "特権ヘルパータスクの実行がタイムアウトしました。"
                                    .to_string(),
                            });
                        }
                        std::thread::sleep(Duration::from_millis(150));
                    }
                }
            }

            let last_result = unsafe { task.LastTaskResult() }
                .map_err(|err| task_err("IRegisteredTask::LastTaskResult", err))?;
            Ok(last_result)
        })
    }
}

fn connect_task_service() -> Result<ITaskService> {
    // SAFETY: Creates the local Task Scheduler COM object in-process.
    let service: ITaskService = unsafe {
        CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)
            .map_err(|err| task_err("CoCreateInstance(TaskScheduler)", err))?
    };
    let empty = VARIANT::default();
    // SAFETY: Connects to local Task Scheduler service.
    unsafe { service.Connect(&empty, &empty, &empty, &empty) }
        .map_err(|err| task_err("ITaskService::Connect", err))?;
    Ok(service)
}

fn get_folder(service: &ITaskService, path: &str) -> Result<ITaskFolder> {
    // SAFETY: `service` is connected and `path` is a valid BSTR.
    unsafe { service.GetFolder(&BSTR::from(path)) }
        .map_err(|err| task_err(&format!("ITaskService::GetFolder({path})"), err))
}

fn get_registered_task(service: &ITaskService) -> Result<IRegisteredTask> {
    let folder = get_folder(service, HELPER_TASK_FOLDER)?;
    // SAFETY: `folder` is valid and `HELPER_TASK_NAME` is a valid BSTR.
    unsafe { folder.GetTask(&BSTR::from(HELPER_TASK_NAME)) }
        .map_err(|err| task_err("ITaskFolder::GetTask(Helper)", err))
}

fn task_err(operation: &str, err: windows::core::Error) -> AppError {
    AppError::TaskScheduler {
        operation: operation.to_string(),
        hresult: err.code().0,
        message: err.message(),
    }
}

fn is_not_found_hresult(hresult: i32) -> bool {
    let code = hresult as u32;
    code == 0x8007_0002 || code == 0x8007_0003
}
