use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::json;
use windows::core::{w, Error as WinError, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_NOT_ALL_ASSIGNED, HANDLE, LUID};
use windows::Win32::Security::{
    AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
    TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::ProcessStatus::{EmptyWorkingSet, EnumProcesses};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SET_QUOTA,
};

use crate::error::{AppError, Result};
use crate::logging::{LogLevel, Logger};

const SYSTEM_MEMORY_LIST_INFORMATION: u32 = 80;
const MEMORY_PURGE_STANDBY_LIST: u32 = 4;
pub const STATUS_PRIVILEGE_NOT_HELD: i32 = -1073741727; // 0xC0000061

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtSetSystemInformation(
        system_information_class: u32,
        system_information: *const core::ffi::c_void,
        system_information_length: u32,
    ) -> i32;
}

/// Physical memory statistics snapshot in megabytes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MemorySnapshot {
    pub total_mb: f64,
    pub free_mb: f64,
    pub used_mb: f64,
    pub used_percent: f64,
}

impl MemorySnapshot {
    /// Builds a snapshot from total and available physical memory in bytes, rounded to 0.1 MB.
    pub fn from_bytes(total_bytes: u64, avail_bytes: u64) -> Self {
        const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
        let total_mb_raw = total_bytes as f64 / BYTES_PER_MIB;
        let free_mb_raw = avail_bytes as f64 / BYTES_PER_MIB;
        let used_mb_raw = (total_mb_raw - free_mb_raw).max(0.0);
        let used_percent_raw = if total_mb_raw > 0.0 {
            (used_mb_raw / total_mb_raw) * 100.0
        } else {
            0.0
        };

        Self {
            total_mb: round1(total_mb_raw),
            free_mb: round1(free_mb_raw),
            used_mb: round1(used_mb_raw),
            used_percent: round1(used_percent_raw),
        }
    }
}

/// Result of trimming process working sets across active processes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct WorkingSetTrimResult {
    pub trimmed_processes: usize,
    pub failed_processes: usize,
}

/// Result of purging the Windows standby list via `NtSetSystemInformation`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct StandbyPurgeResult {
    pub attempted: bool,
    pub nt_status: Option<i32>,
    pub nt_status_hex: Option<String>,
    pub ok: bool,
}

/// Memory evaluation/cleanup summary returned inside `ControllerResult`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MemoryOperationResult {
    pub before: Option<MemorySnapshot>,
    pub after: MemorySnapshot,
    pub freed_mb: f64,
    #[serde(default)]
    pub working_set: Option<WorkingSetTrimResult>,
    #[serde(default)]
    pub standby_list: Option<StandbyPurgeResult>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Controls how long post-cleanup memory sampling waits for OS reclamation to settle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettlePolicy {
    pub max_wait: Duration,
    pub interval: Duration,
    pub improvement_threshold_mb: u32,
}

impl Default for SettlePolicy {
    fn default() -> Self {
        Self {
            max_wait: Duration::from_millis(5000),
            interval: Duration::from_millis(700),
            improvement_threshold_mb: 16,
        }
    }
}

impl SettlePolicy {
    /// Immediate sampling with zero wait (used in fast unit tests).
    pub fn immediate() -> Self {
        Self {
            max_wait: Duration::ZERO,
            interval: Duration::ZERO,
            improvement_threshold_mb: 16,
        }
    }
}

/// Abstraction over physical memory inspection so controller logic is unit-testable.
pub trait MemoryReader {
    fn snapshot(&self) -> Result<MemorySnapshot>;
}

/// Abstraction over working set trim and standby list purge operations.
pub trait MemoryCleaner {
    fn trim_working_sets(&self) -> Result<WorkingSetTrimResult>;
    fn purge_standby_list(&self) -> Result<StandbyPurgeResult>;
}

/// Live Windows memory reader backed by `GlobalMemoryStatusEx`.
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32MemoryReader;

impl MemoryReader for Win32MemoryReader {
    fn snapshot(&self) -> Result<MemorySnapshot> {
        query_global_memory_status()
    }
}

/// Live Windows memory cleaner using `EmptyWorkingSet` and `NtSetSystemInformation`.
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32MemoryCleaner;

impl MemoryCleaner for Win32MemoryCleaner {
    fn trim_working_sets(&self) -> Result<WorkingSetTrimResult> {
        trim_all_working_sets()
    }

    fn purge_standby_list(&self) -> Result<StandbyPurgeResult> {
        enable_profile_single_process_privilege()?;
        let status = call_purge_standby_list();
        let hex = format_ntstatus_hex(status);

        if status == STATUS_PRIVILEGE_NOT_HELD {
            return Err(AppError::NtStatus {
                operation: "NtSetSystemInformation(MemoryPurgeStandbyList)".to_string(),
                status,
                message: format!(
                    "Standby List の解放で特権不足エラー ({hex}) が発生しました。SeProfileSingleProcessPrivilege の取得不具合の可能性があります。"
                ),
            });
        }

        Ok(StandbyPurgeResult {
            attempted: true,
            nt_status: Some(status),
            nt_status_hex: Some(hex),
            ok: status == 0,
        })
    }
}

/// Executes working set trim and optional standby purge, waits for memory to settle, and logs metrics.
pub fn run_memory_cleanup(
    purge_standby: bool,
    reader: &dyn MemoryReader,
    cleaner: &dyn MemoryCleaner,
    logger: &Logger,
) -> Result<MemoryOperationResult> {
    run_memory_cleanup_with_policy(
        purge_standby,
        SettlePolicy::default(),
        reader,
        cleaner,
        logger,
    )
}

/// Same as `run_memory_cleanup` with an explicit `SettlePolicy` (for deterministic testing).
pub fn run_memory_cleanup_with_policy(
    purge_standby: bool,
    settle_policy: SettlePolicy,
    reader: &dyn MemoryReader,
    cleaner: &dyn MemoryCleaner,
    logger: &Logger,
) -> Result<MemoryOperationResult> {
    let before = reader.snapshot()?;
    let mut warnings = Vec::new();

    let working_set = match cleaner.trim_working_sets() {
        Ok(ws) => ws,
        Err(err) => {
            let msg = format!("Working Set trim に失敗しました: {}", err.user_message());
            warnings.push(msg.clone());
            let _ = logger.write(
                LogLevel::Error,
                "working set trim failed",
                json!({ "error": msg }),
            );
            WorkingSetTrimResult::default()
        }
    };

    let standby_list = if purge_standby {
        match cleaner.purge_standby_list() {
            Ok(res) => {
                if !res.ok {
                    let status_label = res
                        .nt_status_hex
                        .clone()
                        .unwrap_or_else(|| "unknown".to_string());
                    let msg =
                        format!("Standby List の解放が NTSTATUS {status_label} を返しました。");
                    warnings.push(msg.clone());
                    let _ = logger.write(
                        LogLevel::Error,
                        "standby list purge failed",
                        json!({ "ntStatus": res.nt_status, "ntStatusHex": status_label }),
                    );
                }
                res
            }
            Err(err) => {
                let msg = format!("Standby List の解放に失敗しました: {}", err.user_message());
                warnings.push(msg.clone());
                let (nt_status, nt_status_hex) = match &err {
                    AppError::NtStatus { status, .. } => {
                        (Some(*status), Some(format_ntstatus_hex(*status)))
                    }
                    _ => (None, None),
                };
                let _ = logger.write(
                    LogLevel::Error,
                    "standby list purge failed",
                    json!({
                        "error": msg,
                        "ntStatus": nt_status,
                        "ntStatusHex": nt_status_hex,
                    }),
                );
                StandbyPurgeResult {
                    attempted: true,
                    nt_status,
                    nt_status_hex,
                    ok: false,
                }
            }
        }
    } else {
        StandbyPurgeResult {
            attempted: false,
            nt_status: None,
            nt_status_hex: None,
            ok: false,
        }
    };

    let after = get_settled_snapshot(reader, settle_policy)?;
    let freed_mb = round1(after.free_mb - before.free_mb);

    logger.write(
        LogLevel::Info,
        "memory cleanup completed",
        json!({
            "beforeFreeMb": before.free_mb,
            "afterFreeMb": after.free_mb,
            "freedMb": freed_mb,
            "trimmedProcesses": working_set.trimmed_processes,
            "trimFailures": working_set.failed_processes,
            "standbyAttempted": standby_list.attempted,
            "standbyOk": standby_list.ok,
            "standbyStatus": standby_list.nt_status,
            "standbyStatusHex": standby_list.nt_status_hex,
        }),
    )?;

    Ok(MemoryOperationResult {
        before: Some(before),
        after,
        freed_mb,
        working_set: Some(working_set),
        standby_list: Some(standby_list),
        warnings,
    })
}

fn get_settled_snapshot(reader: &dyn MemoryReader, policy: SettlePolicy) -> Result<MemorySnapshot> {
    let mut best = reader.snapshot()?;
    if policy.max_wait.is_zero() || policy.interval.is_zero() {
        return Ok(best);
    }

    let mut elapsed = Duration::ZERO;
    let mut quiet_samples = 0u32;
    let threshold = f64::from(policy.improvement_threshold_mb);

    while elapsed < policy.max_wait && quiet_samples < 2 {
        std::thread::sleep(policy.interval);
        elapsed += policy.interval;
        let sample = reader.snapshot()?;
        if sample.free_mb > best.free_mb + threshold {
            best = sample;
            quiet_samples = 0;
        } else {
            quiet_samples += 1;
        }
    }

    Ok(best)
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is a valid Win32 handle owned by this guard.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn query_global_memory_status() -> Result<MemorySnapshot> {
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };

    // SAFETY: `status` is stack-allocated with `dwLength` initialized to its exact byte size.
    unsafe {
        GlobalMemoryStatusEx(&mut status).map_err(|err| AppError::Win32 {
            operation: "GlobalMemoryStatusEx".to_string(),
            code: err.code().0 as u32,
            message: err.message(),
        })?;
    }

    Ok(MemorySnapshot::from_bytes(
        status.ullTotalPhys,
        status.ullAvailPhys,
    ))
}

fn enumerate_process_ids() -> Result<Vec<u32>> {
    let mut capacity = 1024usize;
    loop {
        let mut pids = vec![0u32; capacity];
        let mut bytes_returned: u32 = 0;
        let byte_len = (pids.len() * std::mem::size_of::<u32>()) as u32;

        // SAFETY: `pids` is a valid mutable slice of `capacity` `u32` elements and `bytes_returned` receives the filled byte count.
        unsafe {
            EnumProcesses(pids.as_mut_ptr(), byte_len, &mut bytes_returned).map_err(|err| {
                AppError::Win32 {
                    operation: "EnumProcesses".to_string(),
                    code: err.code().0 as u32,
                    message: err.message(),
                }
            })?;
        }

        if (bytes_returned as usize) < (byte_len as usize) || capacity >= 65536 {
            let count = (bytes_returned as usize) / std::mem::size_of::<u32>();
            pids.truncate(count);
            return Ok(pids);
        }
        capacity *= 2;
    }
}

fn trim_all_working_sets() -> Result<WorkingSetTrimResult> {
    let self_pid = std::process::id();
    let pids = enumerate_process_ids()?;
    let mut trimmed = 0usize;
    let mut failed = 0usize;

    for pid in pids {
        if pid == self_pid {
            continue;
        }
        // SAFETY: `OpenProcess` requests minimum rights needed for `EmptyWorkingSet` (`PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA`).
        let handle = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA,
                false,
                pid,
            )
        };
        let Ok(handle) = handle else {
            failed += 1;
            continue;
        };
        let guard = HandleGuard(handle);

        // SAFETY: `guard.0` is an owned process handle with `PROCESS_SET_QUOTA` and `PROCESS_QUERY_LIMITED_INFORMATION`.
        let trim_ok = unsafe { EmptyWorkingSet(guard.0).is_ok() };
        if trim_ok {
            trimmed += 1;
        } else {
            failed += 1;
        }
    }

    Ok(WorkingSetTrimResult {
        trimmed_processes: trimmed,
        failed_processes: failed,
    })
}

/// Enables `SeProfileSingleProcessPrivilege` on the current process token and verifies `ERROR_NOT_ALL_ASSIGNED`.
pub fn enable_profile_single_process_privilege() -> Result<()> {
    let mut token = HANDLE::default();
    // SAFETY: `GetCurrentProcess()` returns a valid pseudo-handle and `token` receives the opened token handle.
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
            &mut token,
        )
        .map_err(|err| AppError::Privilege {
            privilege: "SeProfileSingleProcessPrivilege".to_string(),
            code: err.code().0 as u32,
            message: err.message(),
        })?;
    }
    let _guard = HandleGuard(token);

    let mut luid = LUID::default();
    let priv_name: PCWSTR = w!("SeProfileSingleProcessPrivilege");
    // SAFETY: `priv_name` is a static null-terminated UTF-16 privilege name and `luid` receives the LUID.
    unsafe {
        LookupPrivilegeValueW(PCWSTR::null(), priv_name, &mut luid).map_err(|err| {
            AppError::Privilege {
                privilege: "SeProfileSingleProcessPrivilege".to_string(),
                code: err.code().0 as u32,
                message: err.message(),
            }
        })?;
    }

    let tp = TOKEN_PRIVILEGES {
        PrivilegeCount: 1,
        Privileges: [LUID_AND_ATTRIBUTES {
            Luid: luid,
            Attributes: SE_PRIVILEGE_ENABLED,
        }],
    };

    // SAFETY: `token` has `TOKEN_ADJUST_PRIVILEGES` and `tp` is a valid 1-element `TOKEN_PRIVILEGES` struct.
    // `AdjustTokenPrivileges` can return Ok(()) even when not all privileges were assigned, so `GetLastError` must be checked.
    unsafe {
        AdjustTokenPrivileges(token, false, Some(&tp), 0, None, None).map_err(|err| {
            AppError::Privilege {
                privilege: "SeProfileSingleProcessPrivilege".to_string(),
                code: err.code().0 as u32,
                message: err.message(),
            }
        })?;

        let last_err = GetLastError();
        if last_err == ERROR_NOT_ALL_ASSIGNED {
            let win_err = WinError::from_hresult(windows::core::HRESULT::from_win32(last_err.0));
            return Err(AppError::Privilege {
                privilege: "SeProfileSingleProcessPrivilege".to_string(),
                code: last_err.0,
                message: format!(
                    "特権がプロセス トークンに割り当てられていません (管理者権限が必要です): {}",
                    win_err.message()
                ),
            });
        }
    }

    Ok(())
}

fn call_purge_standby_list() -> i32 {
    let command: u32 = MEMORY_PURGE_STANDBY_LIST;
    // SAFETY: `NtSetSystemInformation(80, &command, 4)` passes a valid 4-byte `u32` command on the stack.
    unsafe {
        NtSetSystemInformation(
            SYSTEM_MEMORY_LIST_INFORMATION,
            (&command as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    }
}

pub fn format_ntstatus_hex(status: i32) -> String {
    format!("0x{:08X}", status as u32)
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}
