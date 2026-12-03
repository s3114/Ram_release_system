use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use ramrelease_core::{
    enable_profile_single_process_privilege, format_ntstatus_hex, run_memory_cleanup_with_policy,
    AppError, AppPaths, Logger, MemoryCleaner, MemoryReader, MemorySnapshot, PrivilegeProbe,
    Result, SettlePolicy, StandbyPurgeResult, Win32MemoryCleaner, Win32PrivilegeProbe,
    WorkingSetTrimResult, STATUS_PRIVILEGE_NOT_HELD,
};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("ramrelease_p3_{prefix}_{pid}_{id}"));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct SequenceMemoryReader {
    calls: AtomicUsize,
}

impl SequenceMemoryReader {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
}

impl MemoryReader for SequenceMemoryReader {
    fn snapshot(&self) -> Result<MemorySnapshot> {
        let idx = self.calls.fetch_add(1, Ordering::Relaxed);
        let avail_gb = if idx == 0 { 6 } else { 8 };
        Ok(MemorySnapshot::from_bytes(
            16 * 1024 * 1024 * 1024,
            avail_gb * 1024 * 1024 * 1024,
        ))
    }
}

struct MockCleaner {
    fail_trim: bool,
    standby_outcome: StandbyMockOutcome,
    standby_called: AtomicBool,
}

enum StandbyMockOutcome {
    Success,
    PrivilegeNotHeld,
}

impl MemoryCleaner for MockCleaner {
    fn trim_working_sets(&self) -> Result<WorkingSetTrimResult> {
        if self.fail_trim {
            return Err(AppError::Win32 {
                operation: "EnumProcesses".to_string(),
                code: 5,
                message: "Access is denied".to_string(),
            });
        }
        Ok(WorkingSetTrimResult {
            trimmed_processes: 120,
            failed_processes: 12,
        })
    }

    fn purge_standby_list(&self) -> Result<StandbyPurgeResult> {
        self.standby_called.store(true, Ordering::Release);
        match self.standby_outcome {
            StandbyMockOutcome::Success => Ok(StandbyPurgeResult {
                attempted: true,
                nt_status: Some(0),
                nt_status_hex: Some(format_ntstatus_hex(0)),
                ok: true,
            }),
            StandbyMockOutcome::PrivilegeNotHeld => Err(AppError::NtStatus {
                operation: "NtSetSystemInformation(MemoryPurgeStandbyList)".to_string(),
                status: STATUS_PRIVILEGE_NOT_HELD,
                message: "特権不足エラー (0xC0000061)".to_string(),
            }),
        }
    }
}

#[test]
fn memory_cleanup_records_freed_mb_trim_counts_and_standby_ok() {
    let tmp = TempDir::new("ok");
    let paths = AppPaths::new(&tmp.path);
    let logger = Logger::new(paths.logs_dir());
    let reader = SequenceMemoryReader::new();
    let cleaner = MockCleaner {
        fail_trim: false,
        standby_outcome: StandbyMockOutcome::Success,
        standby_called: AtomicBool::new(false),
    };

    let res =
        run_memory_cleanup_with_policy(true, SettlePolicy::immediate(), &reader, &cleaner, &logger)
            .expect("memory cleanup succeeds");

    assert!(cleaner.standby_called.load(Ordering::Acquire));
    assert_eq!(res.freed_mb, 2048.0);
    assert_eq!(
        res.working_set,
        Some(WorkingSetTrimResult {
            trimmed_processes: 120,
            failed_processes: 12,
        })
    );
    assert_eq!(
        res.standby_list,
        Some(StandbyPurgeResult {
            attempted: true,
            nt_status: Some(0),
            nt_status_hex: Some("0x00000000".to_string()),
            ok: true,
        })
    );
    assert!(res.warnings.is_empty());

    let logs = logger.read_recent(10).expect("read logs");
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].message, "memory cleanup completed");
    assert_eq!(logs[0].meta["standbyOk"], true);
    assert_eq!(logs[0].meta["standbyStatusHex"], "0x00000000");
}

#[test]
fn memory_cleanup_skips_standby_when_disabled_and_surfaces_0xc0000061_or_trim_errors() {
    let tmp = TempDir::new("disabled_and_err");
    let paths = AppPaths::new(&tmp.path);
    let logger = Logger::new(paths.logs_dir());
    let reader = SequenceMemoryReader::new();

    // Standby disabled
    let cleaner_skip = MockCleaner {
        fail_trim: false,
        standby_outcome: StandbyMockOutcome::Success,
        standby_called: AtomicBool::new(false),
    };
    let skipped = run_memory_cleanup_with_policy(
        false,
        SettlePolicy::immediate(),
        &reader,
        &cleaner_skip,
        &logger,
    )
    .expect("cleanup without standby");
    assert!(!cleaner_skip.standby_called.load(Ordering::Acquire));
    assert_eq!(
        skipped.standby_list,
        Some(StandbyPurgeResult {
            attempted: false,
            nt_status: None,
            nt_status_hex: None,
            ok: false,
        })
    );

    // Trim error + 0xC0000061 privilege failure must both appear in warnings & logs
    let cleaner_err = MockCleaner {
        fail_trim: true,
        standby_outcome: StandbyMockOutcome::PrivilegeNotHeld,
        standby_called: AtomicBool::new(false),
    };
    let errored = run_memory_cleanup_with_policy(
        true,
        SettlePolicy::immediate(),
        &reader,
        &cleaner_err,
        &logger,
    )
    .expect("cleanup returns partial result with warnings");

    assert_eq!(errored.warnings.len(), 2);
    assert!(errored.warnings[0].contains("Working Set trim"));
    assert!(errored.warnings[1].contains("0xC0000061"));
    let standby = errored.standby_list.expect("standby result");
    assert!(standby.attempted);
    assert!(!standby.ok);
    assert_eq!(standby.nt_status, Some(STATUS_PRIVILEGE_NOT_HELD));
    assert_eq!(standby.nt_status_hex.as_deref(), Some("0xC0000061"));
}

#[test]
fn win32_privilege_and_standby_behavior_matches_current_elevation() {
    let elevated = Win32PrivilegeProbe
        .is_elevated()
        .expect("TokenElevation check");

    let priv_res = enable_profile_single_process_privilege();
    if elevated {
        priv_res.expect("elevated process must enable SeProfileSingleProcessPrivilege");
        let purge = Win32MemoryCleaner
            .purge_standby_list()
            .expect("elevated standby purge should not return 0xC0000061");
        assert!(purge.ok);
        assert_eq!(purge.nt_status, Some(0));
    } else {
        assert!(matches!(
            priv_res,
            Err(AppError::Privilege { code: 1300, .. })
        ));
    }
}
