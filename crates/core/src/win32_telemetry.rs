use windows::core::{w, BSTR, PCWSTR};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, RPC_E_CHANGED_MODE, VARIANT_BOOL,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WOW64_64KEY, REG_DWORD,
    REG_OPTION_NON_VOLATILE, REG_VALUE_TYPE,
};
use windows::Win32::System::TaskScheduler::{ITaskService, TaskScheduler};
use windows::Win32::System::Variant::VARIANT;

use crate::error::{AppError, Result};
use crate::logging::now_rfc3339;
use crate::state::{SavedRegistryValue, SavedTaskState};
use crate::telemetry::{
    ensure_allowed_telemetry_task, make_saved_registry_value, split_task_path, TelemetryManager,
    TELEMETRY_REG_SUBKEY, TELEMETRY_REG_VALUE_NAME,
};

/// Live Windows COM (`ITaskService`) and Registry implementation of `TelemetryManager`.
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32TelemetryManager;

struct ComApartmentGuard {
    should_uninit: bool,
}

impl ComApartmentGuard {
    fn init() -> Result<Self> {
        // SAFETY: Initializes COM on the current thread; handles `RPC_E_CHANGED_MODE` when a caller (e.g., Tauri UI thread) already initialized STA.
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

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            // SAFETY: Paired with a successful `CoInitializeEx` on this thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an open registry key handle returned by `RegOpenKeyExW` or `RegCreateKeyExW`.
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn with_com_apartment<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    let com = ComApartmentGuard::init()?;
    let result = f();
    drop(com);
    result
}

impl TelemetryManager for Win32TelemetryManager {
    fn query_task(&self, task_path: &str) -> Result<SavedTaskState> {
        ensure_allowed_telemetry_task(task_path)?;
        with_com_apartment(|| {
            let service = connect_task_service()?;
            let (folder_path, task_name) = split_task_path(task_path)?;

            let folder = match get_folder(&service, folder_path) {
                Ok(f) => f,
                Err(AppError::TaskScheduler { hresult, .. }) if is_not_found_hresult(hresult) => {
                    return Ok(SavedTaskState {
                        task_path: task_path.to_string(),
                        was_enabled: false,
                        existed: false,
                        timestamp: now_rfc3339(),
                    });
                }
                Err(err) => return Err(err),
            };

            let task = match get_task(&folder, task_name) {
                Ok(t) => t,
                Err(AppError::TaskScheduler { hresult, .. }) if is_not_found_hresult(hresult) => {
                    return Ok(SavedTaskState {
                        task_path: task_path.to_string(),
                        was_enabled: false,
                        existed: false,
                        timestamp: now_rfc3339(),
                    });
                }
                Err(err) => return Err(err),
            };

            // SAFETY: `task` is a valid `IRegisteredTask` COM pointer.
            let enabled = unsafe { task.Enabled() }
                .map_err(|err| task_err(&format!("IRegisteredTask::Enabled({task_path})"), err))?;

            Ok(SavedTaskState {
                task_path: task_path.to_string(),
                was_enabled: enabled.as_bool(),
                existed: true,
                timestamp: now_rfc3339(),
            })
        })
    }

    fn set_task_enabled(&self, task_path: &str, enabled: bool) -> Result<()> {
        ensure_allowed_telemetry_task(task_path)?;
        with_com_apartment(|| {
            let service = connect_task_service()?;
            let (folder_path, task_name) = split_task_path(task_path)?;

            let folder = get_folder(&service, folder_path)?;
            let task = get_task(&folder, task_name)?;

            let desired = VARIANT_BOOL::from(enabled);
            // SAFETY: `task` is a valid `IRegisteredTask` COM pointer.
            unsafe { task.SetEnabled(desired) }.map_err(|err| {
                task_err(&format!("IRegisteredTask::SetEnabled({task_path})"), err)
            })?;

            // Verify post-condition directly via COM as required by §2 #4.
            // SAFETY: `task` is a valid `IRegisteredTask` COM pointer.
            let actual = unsafe { task.Enabled() }.map_err(|err| {
                task_err(
                    &format!("IRegisteredTask::Enabled(verify, {task_path})"),
                    err,
                )
            })?;

            if actual.as_bool() != enabled {
                return Err(AppError::TaskScheduler {
                    operation: format!("VerifyTaskEnabled({task_path})"),
                    hresult: -1,
                    message: format!(
                        "タスク {task_path} の有効状態を {enabled} へ変更しましたが検証で {} でした。",
                        actual.as_bool()
                    ),
                });
            }

            Ok(())
        })
    }

    fn query_allow_telemetry(&self) -> Result<SavedRegistryValue> {
        let mut hkey = HKEY::default();
        let subkey = to_wide(TELEMETRY_REG_SUBKEY);
        // SAFETY: Opens HKLM telemetry policy key read-only in the 64-bit registry view.
        let open_err = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(subkey.as_ptr()),
                None,
                KEY_READ | KEY_WOW64_64KEY,
                &mut hkey,
            )
        };

        if open_err == ERROR_FILE_NOT_FOUND || open_err == ERROR_PATH_NOT_FOUND {
            return Ok(make_saved_registry_value(false, None));
        }
        if open_err != ERROR_SUCCESS {
            return Err(reg_err("RegOpenKeyExW(AllowTelemetry)", open_err.0));
        }
        let _guard = RegKeyGuard(hkey);

        let value_name = to_wide(TELEMETRY_REG_VALUE_NAME);
        let mut reg_type = REG_VALUE_TYPE::default();
        let mut data = [0u8; 4];
        let mut data_len = data.len() as u32;

        // SAFETY: `hkey` is open for `KEY_READ`, `data` is 4 bytes for `REG_DWORD`.
        let query_err = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                None,
                Some(&mut reg_type),
                Some(data.as_mut_ptr()),
                Some(&mut data_len),
            )
        };

        if query_err == ERROR_FILE_NOT_FOUND {
            return Ok(make_saved_registry_value(false, None));
        }
        if query_err != ERROR_SUCCESS {
            return Err(reg_err("RegQueryValueExW(AllowTelemetry)", query_err.0));
        }

        if reg_type != REG_DWORD || data_len != 4 {
            return Err(AppError::State(format!(
                "AllowTelemetry の型が想定外です (type={}, len={data_len})",
                reg_type.0
            )));
        }

        let dword = u32::from_le_bytes(data);
        Ok(make_saved_registry_value(true, Some(dword)))
    }

    fn set_allow_telemetry_zero(&self) -> Result<()> {
        write_allow_telemetry_dword(0)
    }

    fn restore_allow_telemetry(&self, saved: &SavedRegistryValue) -> Result<()> {
        if saved.existed {
            let value = saved.previous_dword.ok_or_else(|| {
                AppError::State("保存済みの AllowTelemetry 値が見つかりません。".to_string())
            })?;
            write_allow_telemetry_dword(value)
        } else {
            delete_allow_telemetry_value()
        }
    }
}

fn connect_task_service() -> Result<ITaskService> {
    // SAFETY: Creates the local Task Scheduler COM object in-process.
    let service: ITaskService = unsafe {
        CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)
            .map_err(|err| task_err("CoCreateInstance(TaskScheduler)", err))?
    };

    let empty = VARIANT::default();
    // SAFETY: `Connect` with 4 empty `VARIANT`s connects to the local machine's Task Scheduler service.
    unsafe { service.Connect(&empty, &empty, &empty, &empty) }
        .map_err(|err| task_err("ITaskService::Connect", err))?;

    Ok(service)
}

fn get_folder(
    service: &ITaskService,
    folder_path: &str,
) -> Result<windows::Win32::System::TaskScheduler::ITaskFolder> {
    let bstr = BSTR::from(folder_path);
    // SAFETY: `service` is connected and `bstr` is a valid BSTR folder path.
    unsafe { service.GetFolder(&bstr) }
        .map_err(|err| task_err(&format!("ITaskService::GetFolder({folder_path})"), err))
}

fn get_task(
    folder: &windows::Win32::System::TaskScheduler::ITaskFolder,
    task_name: &str,
) -> Result<windows::Win32::System::TaskScheduler::IRegisteredTask> {
    let bstr = BSTR::from(task_name);
    // SAFETY: `folder` is a valid `ITaskFolder` and `bstr` is a valid BSTR task name.
    unsafe { folder.GetTask(&bstr) }
        .map_err(|err| task_err(&format!("ITaskFolder::GetTask({task_name})"), err))
}

fn write_allow_telemetry_dword(value: u32) -> Result<()> {
    let mut hkey = HKEY::default();
    let subkey = to_wide(TELEMETRY_REG_SUBKEY);
    // SAFETY: Creates or opens the policy key in the 64-bit HKLM hive with `KEY_SET_VALUE`.
    let create_err = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE | KEY_WOW64_64KEY,
            None,
            &mut hkey,
            None,
        )
    };

    if create_err != ERROR_SUCCESS {
        return Err(reg_err("RegCreateKeyExW(AllowTelemetry)", create_err.0));
    }
    let _guard = RegKeyGuard(hkey);

    let bytes = value.to_le_bytes();
    let val_name = to_wide(TELEMETRY_REG_VALUE_NAME);
    // SAFETY: `hkey` is open with `KEY_SET_VALUE` and `bytes` is a 4-byte `REG_DWORD`.
    let set_err = unsafe {
        RegSetValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            None,
            REG_DWORD,
            Some(&bytes),
        )
    };
    if set_err != ERROR_SUCCESS {
        return Err(reg_err("RegSetValueExW(AllowTelemetry)", set_err.0));
    }
    Ok(())
}

fn delete_allow_telemetry_value() -> Result<()> {
    let mut hkey = HKEY::default();
    let subkey = to_wide(TELEMETRY_REG_SUBKEY);
    // SAFETY: Opens the policy key in the 64-bit HKLM hive with `KEY_SET_VALUE`.
    let open_err = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            None,
            KEY_SET_VALUE | KEY_WOW64_64KEY,
            &mut hkey,
        )
    };

    if open_err == ERROR_FILE_NOT_FOUND || open_err == ERROR_PATH_NOT_FOUND {
        return Ok(());
    }
    if open_err != ERROR_SUCCESS {
        return Err(reg_err("RegOpenKeyExW(AllowTelemetry delete)", open_err.0));
    }
    let _guard = RegKeyGuard(hkey);

    let del_err = unsafe { RegDeleteValueW(hkey, w!("AllowTelemetry")) };
    if del_err == ERROR_FILE_NOT_FOUND || del_err == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(reg_err("RegDeleteValueW(AllowTelemetry)", del_err.0))
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn task_err(operation: &str, err: windows::core::Error) -> AppError {
    AppError::TaskScheduler {
        operation: operation.to_string(),
        hresult: err.code().0,
        message: err.message(),
    }
}

fn reg_err(operation: &str, code: u32) -> AppError {
    let hresult = windows::core::HRESULT::from_win32(code);
    AppError::Win32 {
        operation: operation.to_string(),
        code,
        message: windows::core::Error::from_hresult(hresult).message(),
    }
}

fn is_not_found_hresult(hresult: i32) -> bool {
    let code = hresult as u32;
    code == 0x8007_0002 || code == 0x8007_0003
}
