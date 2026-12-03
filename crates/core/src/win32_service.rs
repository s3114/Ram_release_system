use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::time::{Duration, Instant};

use windows::core::{Error as WinError, PCWSTR};
use windows::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST,
    ERROR_SERVICE_NOT_ACTIVE,
};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
    EnumDependentServicesW, OpenSCManagerW, OpenServiceW, QueryServiceConfig2W,
    QueryServiceConfigW, QueryServiceStatusEx, StartServiceW, ENUM_SERVICE_STATUSW,
    ENUM_SERVICE_TYPE, QUERY_SERVICE_CONFIGW, SC_HANDLE, SC_MANAGER_CONNECT,
    SC_STATUS_PROCESS_INFO, SERVICE_ACTIVE, SERVICE_AUTO_START, SERVICE_CHANGE_CONFIG,
    SERVICE_CONFIG_DELAYED_AUTO_START_INFO, SERVICE_CONTINUE_PENDING, SERVICE_CONTROL_STOP,
    SERVICE_DELAYED_AUTO_START_INFO, SERVICE_DEMAND_START, SERVICE_DISABLED,
    SERVICE_ENUMERATE_DEPENDENTS, SERVICE_ERROR, SERVICE_NO_CHANGE, SERVICE_PAUSED,
    SERVICE_PAUSE_PENDING, SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_RUNNING,
    SERVICE_START, SERVICE_START_PENDING, SERVICE_START_TYPE, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_PROCESS, SERVICE_STOP, SERVICE_STOPPED,
    SERVICE_STOP_PENDING,
};

use crate::error::{AppError, Result};
use crate::logging::now_rfc3339;
use crate::selection::{is_allowed_service, is_forbidden_service};
use crate::service::{ServiceManager, ServiceRuntimeStatus, ServiceSnapshot};
use crate::state::SavedStartType;

const SERVICE_WAIT_TIMEOUT: Duration = Duration::from_secs(15);
const SERVICE_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Live Windows Service Control Manager (SCM) client.
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32ServiceManager;

struct ScHandleGuard(SC_HANDLE);

impl Drop for ScHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is a valid SCM or service handle owned by this guard.
            unsafe {
                let _ = CloseServiceHandle(self.0);
            }
        }
    }
}

impl ServiceManager for Win32ServiceManager {
    fn query_service(&self, name: &str, profile_name: &str) -> Result<ServiceSnapshot> {
        let scm = open_scm(SC_MANAGER_CONNECT)?;
        let service = match open_service(
            scm.0,
            name,
            SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG | SERVICE_ENUMERATE_DEPENDENTS,
        ) {
            Ok(handle) => handle,
            Err(AppError::Win32 { code, .. })
                if win32_matches(code, ERROR_SERVICE_DOES_NOT_EXIST.0) =>
            {
                return Ok(ServiceSnapshot {
                    service_name: name.to_string(),
                    display_name: String::new(),
                    status: ServiceRuntimeStatus::NotFound,
                    start_type: None,
                    delayed_auto_start: false,
                    was_running: false,
                    dependent_services: Vec::new(),
                    timestamp: now_rfc3339(),
                    profile_name: profile_name.to_string(),
                    planned_action: "skip".to_string(),
                    warning: "service not found".to_string(),
                });
            }
            Err(err) => return Err(err),
        };

        let status_proc = query_status_ex(service.0, name)?;
        let runtime_status = map_runtime_status(status_proc.dwCurrentState);
        let (display_name, start_type) = query_config(service.0, name)?;
        let delayed_auto_start = if start_type == Some(SavedStartType::Automatic) {
            query_delayed_auto_start(service.0, name)?
        } else {
            false
        };
        let dependent_services = query_running_dependents(service.0, name)?;

        Ok(ServiceSnapshot {
            service_name: name.to_string(),
            display_name,
            status: runtime_status,
            start_type,
            delayed_auto_start,
            was_running: runtime_status == ServiceRuntimeStatus::Running,
            dependent_services,
            timestamp: now_rfc3339(),
            profile_name: profile_name.to_string(),
            planned_action: String::new(),
            warning: String::new(),
        })
    }

    fn stop_service(&self, name: &str, force_dependents: bool) -> Result<Vec<String>> {
        ensure_mutatable_service(name)?;

        let scm = open_scm(SC_MANAGER_CONNECT)?;
        let service = open_service(
            scm.0,
            name,
            SERVICE_STOP | SERVICE_QUERY_STATUS | SERVICE_ENUMERATE_DEPENDENTS,
        )?;

        let mut stopped_dependents = Vec::new();
        let dependents = query_running_dependents(service.0, name)?;
        if !dependents.is_empty() {
            if !force_dependents {
                return Err(AppError::Validation(format!(
                    "サービス {name} には実行中の依存サービスがあります: {}",
                    dependents.join(", ")
                )));
            }
            // `EnumDependentServicesW` returns dependents in dependency order (leaf dependents first).
            for dep in dependents {
                if is_forbidden_service(&dep) {
                    return Err(AppError::Validation(format!(
                        "禁止サービス ({dep}) が依存しているため {name} を強制停止できません。"
                    )));
                }
                let dep_handle = open_service(scm.0, &dep, SERVICE_STOP | SERVICE_QUERY_STATUS)?;
                stop_and_wait(dep_handle.0, &dep)?;
                stopped_dependents.push(dep);
            }
        }

        stop_and_wait(service.0, name)?;
        Ok(stopped_dependents)
    }

    fn start_service(&self, name: &str) -> Result<()> {
        ensure_mutatable_service(name)?;

        let scm = open_scm(SC_MANAGER_CONNECT)?;
        let service = open_service(scm.0, name, SERVICE_START | SERVICE_QUERY_STATUS)?;

        // SAFETY: `service.0` is an open handle with `SERVICE_START` right; `None` starts with 0 args.
        let res = unsafe { StartServiceW(service.0, None) };
        match res {
            Ok(()) => {}
            Err(err) if win32_matches_error(&err, ERROR_SERVICE_ALREADY_RUNNING.0) => return Ok(()),
            Err(err) => {
                return Err(win32_err(&format!("StartServiceW({name})"), err));
            }
        }

        wait_for_state(service.0, name, SERVICE_RUNNING)
    }

    fn set_startup_type(
        &self,
        name: &str,
        start_type: SavedStartType,
        delayed_auto_start: bool,
    ) -> Result<()> {
        ensure_mutatable_service(name)?;

        let scm = open_scm(SC_MANAGER_CONNECT)?;
        let service = open_service(scm.0, name, SERVICE_CHANGE_CONFIG)?;
        let win_start_type = match start_type {
            SavedStartType::Automatic => SERVICE_AUTO_START,
            SavedStartType::Manual => SERVICE_DEMAND_START,
            SavedStartType::Disabled => SERVICE_DISABLED,
        };

        // SAFETY: `service.0` is opened with `SERVICE_CHANGE_CONFIG`; `SERVICE_NO_CHANGE` leaves other fields unchanged.
        unsafe {
            ChangeServiceConfigW(
                service.0,
                ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
                win_start_type,
                SERVICE_ERROR(SERVICE_NO_CHANGE),
                PCWSTR::null(),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
            )
            .map_err(|err| win32_err(&format!("ChangeServiceConfigW({name})"), err))?;
        }

        if start_type == SavedStartType::Automatic {
            let info = SERVICE_DELAYED_AUTO_START_INFO {
                fDelayedAutostart: delayed_auto_start.into(),
            };
            // SAFETY: `info` is stack-allocated and lives across the synchronous Win32 call.
            unsafe {
                ChangeServiceConfig2W(
                    service.0,
                    SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
                    Some((&info as *const SERVICE_DELAYED_AUTO_START_INFO).cast()),
                )
                .map_err(|err| {
                    win32_err(
                        &format!("ChangeServiceConfig2W(DelayedAutoStart, {name})"),
                        err,
                    )
                })?;
            }
        }

        Ok(())
    }
}

fn ensure_mutatable_service(name: &str) -> Result<()> {
    if is_forbidden_service(name) || !is_allowed_service(name) {
        return Err(AppError::Validation(format!(
            "許可リスト外のサービス ({name}) は変更できません。"
        )));
    }
    Ok(())
}

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

fn open_scm(desired_access: u32) -> Result<ScHandleGuard> {
    // SAFETY: `PCWSTR::null()` opens the local machine's active SCM database.
    let handle = unsafe {
        OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), desired_access)
            .map_err(|err| win32_err("OpenSCManagerW", err))?
    };
    Ok(ScHandleGuard(handle))
}

fn open_service(scm: SC_HANDLE, name: &str, desired_access: u32) -> Result<ScHandleGuard> {
    let wide = to_wide(name);
    // SAFETY: `scm` is a valid SCM handle and `wide` is null-terminated UTF-16.
    let handle = unsafe {
        OpenServiceW(scm, PCWSTR(wide.as_ptr()), desired_access)
            .map_err(|err| win32_err(&format!("OpenServiceW({name})"), err))?
    };
    Ok(ScHandleGuard(handle))
}

fn query_status_ex(service: SC_HANDLE, name: &str) -> Result<SERVICE_STATUS_PROCESS> {
    let mut buf = vec![0u8; std::mem::size_of::<SERVICE_STATUS_PROCESS>()];
    let mut needed: u32 = 0;

    // SAFETY: `buf` is sized to `SERVICE_STATUS_PROCESS` and receives the status structure.
    unsafe {
        QueryServiceStatusEx(service, SC_STATUS_PROCESS_INFO, Some(&mut buf), &mut needed)
            .map_err(|err| win32_err(&format!("QueryServiceStatusEx({name})"), err))?;
    }

    // SAFETY: `QueryServiceStatusEx` succeeded with buffer size `size_of::<SERVICE_STATUS_PROCESS>()`.
    let status = unsafe { std::ptr::read_unaligned(buf.as_ptr().cast::<SERVICE_STATUS_PROCESS>()) };
    Ok(status)
}

fn query_config(service: SC_HANDLE, name: &str) -> Result<(String, Option<SavedStartType>)> {
    let mut needed: u32 = 0;
    // SAFETY: First call with `None` and `0` buffer size queries required byte count.
    let first = unsafe { QueryServiceConfigW(service, None, 0, &mut needed) };
    if let Err(err) = first {
        if !win32_matches_error(&err, ERROR_INSUFFICIENT_BUFFER.0) {
            return Err(win32_err(&format!("QueryServiceConfigW({name})"), err));
        }
    }

    let mut buffer =
        vec![0u8; needed.max(std::mem::size_of::<QUERY_SERVICE_CONFIGW>() as u32) as usize];
    let mut bytes_needed = 0u32;

    // SAFETY: `buffer` is allocated to `needed` bytes and aligned for byte access; `read_unaligned` is used below.
    unsafe {
        QueryServiceConfigW(
            service,
            Some(buffer.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>()),
            buffer.len() as u32,
            &mut bytes_needed,
        )
        .map_err(|err| win32_err(&format!("QueryServiceConfigW({name})"), err))?;
    }

    // SAFETY: `buffer` contains a valid `QUERY_SERVICE_CONFIGW` followed by null-terminated UTF-16 strings within `buffer`.
    let cfg = unsafe { std::ptr::read_unaligned(buffer.as_ptr().cast::<QUERY_SERVICE_CONFIGW>()) };
    // SAFETY: `lpDisplayName` points into `buffer` and is null-terminated by Win32.
    let display_name = unsafe { pwstr_to_string(cfg.lpDisplayName.0) };

    let start_type = map_start_type(cfg.dwStartType);
    Ok((display_name, start_type))
}

fn query_delayed_auto_start(service: SC_HANDLE, name: &str) -> Result<bool> {
    let mut buf = vec![0u8; std::mem::size_of::<SERVICE_DELAYED_AUTO_START_INFO>()];
    let mut needed = 0u32;

    // SAFETY: `buf` is sized to `SERVICE_DELAYED_AUTO_START_INFO`.
    unsafe {
        QueryServiceConfig2W(
            service,
            SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
            Some(&mut buf),
            &mut needed,
        )
        .map_err(|err| {
            win32_err(
                &format!("QueryServiceConfig2W(DelayedAutoStart, {name})"),
                err,
            )
        })?;
    }

    // SAFETY: `QueryServiceConfig2W` succeeded and filled `SERVICE_DELAYED_AUTO_START_INFO`.
    let info =
        unsafe { std::ptr::read_unaligned(buf.as_ptr().cast::<SERVICE_DELAYED_AUTO_START_INFO>()) };
    Ok(info.fDelayedAutostart.as_bool())
}

fn query_running_dependents(service: SC_HANDLE, name: &str) -> Result<Vec<String>> {
    let mut needed: u32 = 0;
    let mut count: u32 = 0;

    // SAFETY: First call queries required buffer size for active dependent services.
    let first = unsafe {
        EnumDependentServicesW(service, SERVICE_ACTIVE, None, 0, &mut needed, &mut count)
    };
    match first {
        Ok(()) => return Ok(Vec::new()),
        Err(err) if win32_matches_error(&err, ERROR_INSUFFICIENT_BUFFER.0) => {}
        Err(err) => return Err(win32_err(&format!("EnumDependentServicesW({name})"), err)),
    }

    if needed == 0 {
        return Ok(Vec::new());
    }

    let mut buffer = vec![0u8; needed as usize];
    // SAFETY: `buffer` is allocated with `needed` bytes and `count` receives the element count.
    unsafe {
        EnumDependentServicesW(
            service,
            SERVICE_ACTIVE,
            Some(buffer.as_mut_ptr().cast::<ENUM_SERVICE_STATUSW>()),
            buffer.len() as u32,
            &mut needed,
            &mut count,
        )
        .map_err(|err| win32_err(&format!("EnumDependentServicesW({name})"), err))?;
    }

    let mut names = Vec::with_capacity(count as usize);
    let stride = std::mem::size_of::<ENUM_SERVICE_STATUSW>();
    for idx in 0..count as usize {
        let offset = idx * stride;
        if offset + stride > buffer.len() {
            break;
        }
        // SAFETY: `offset + stride <= buffer.len()` and `lpServiceName` points to a null-terminated UTF-16 string in `buffer`.
        let entry = unsafe {
            std::ptr::read_unaligned(buffer.as_ptr().add(offset).cast::<ENUM_SERVICE_STATUSW>())
        };
        let dep_name = unsafe { pwstr_to_string(entry.lpServiceName.0) };
        if !dep_name.is_empty() {
            names.push(dep_name);
        }
    }

    Ok(names)
}

fn stop_and_wait(service: SC_HANDLE, name: &str) -> Result<()> {
    let mut svc_status = SERVICE_STATUS::default();
    // SAFETY: `service` is opened with `SERVICE_STOP` and `svc_status` receives the control status.
    let res = unsafe { ControlService(service, SERVICE_CONTROL_STOP, &mut svc_status) };
    match res {
        Ok(()) => {}
        Err(err) if win32_matches_error(&err, ERROR_SERVICE_NOT_ACTIVE.0) => return Ok(()),
        Err(err) => return Err(win32_err(&format!("ControlService(STOP, {name})"), err)),
    }

    wait_for_state(service, name, SERVICE_STOPPED)
}

fn wait_for_state(
    service: SC_HANDLE,
    name: &str,
    desired: SERVICE_STATUS_CURRENT_STATE,
) -> Result<()> {
    let deadline = Instant::now() + SERVICE_WAIT_TIMEOUT;
    loop {
        let status = query_status_ex(service, name)?;
        if status.dwCurrentState == desired {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(AppError::Win32 {
                operation: format!("WaitForServiceState({name}, {})", desired.0),
                code: 1460, // ERROR_TIMEOUT
                message: format!(
                    "サービス {name} が制限時間内に目的の状態へ遷移しませんでした (現在状態コード: {})",
                    status.dwCurrentState.0
                ),
            });
        }
        std::thread::sleep(SERVICE_POLL_INTERVAL);
    }
}

/// Converts a null-terminated UTF-16 pointer into a Rust `String`.
///
/// # Safety
/// `ptr` must either be null or point to a valid null-terminated UTF-16 string within a live buffer.
unsafe fn pwstr_to_string(ptr: *const u16) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(ptr, len);
    String::from_utf16_lossy(slice)
}

fn map_runtime_status(state: SERVICE_STATUS_CURRENT_STATE) -> ServiceRuntimeStatus {
    match state {
        SERVICE_RUNNING => ServiceRuntimeStatus::Running,
        SERVICE_STOPPED => ServiceRuntimeStatus::Stopped,
        SERVICE_PAUSED => ServiceRuntimeStatus::Paused,
        SERVICE_START_PENDING => ServiceRuntimeStatus::StartPending,
        SERVICE_STOP_PENDING => ServiceRuntimeStatus::StopPending,
        SERVICE_PAUSE_PENDING => ServiceRuntimeStatus::PausePending,
        SERVICE_CONTINUE_PENDING => ServiceRuntimeStatus::ContinuePending,
        other => ServiceRuntimeStatus::Unknown(other.0),
    }
}

fn map_start_type(start: SERVICE_START_TYPE) -> Option<SavedStartType> {
    match start {
        SERVICE_AUTO_START => Some(SavedStartType::Automatic),
        SERVICE_DEMAND_START => Some(SavedStartType::Manual),
        SERVICE_DISABLED => Some(SavedStartType::Disabled),
        _ => Some(SavedStartType::Manual),
    }
}

fn win32_err(operation: &str, err: WinError) -> AppError {
    AppError::Win32 {
        operation: operation.to_string(),
        code: err.code().0 as u32,
        message: err.message(),
    }
}

fn win32_matches(hresult_or_code: u32, win32_code: u32) -> bool {
    hresult_or_code == win32_code
        || ((hresult_or_code & 0xFFFF_0000) == 0x8007_0000
            && (hresult_or_code & 0x0000_FFFF) == win32_code)
}

fn win32_matches_error(err: &WinError, win32_code: u32) -> bool {
    win32_matches(err.code().0 as u32, win32_code)
}
