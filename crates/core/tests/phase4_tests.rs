use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use ramrelease_core::{
    ensure_allowed_telemetry_task, make_saved_registry_value, run_apply_with_policy, run_restore,
    split_task_path, AppError, AppPaths, Config, Logger, MemoryCleaner, MemoryReader,
    MemorySnapshot, OperationMode, PrivilegeProbe, Result, SavedRegistryValue, SavedStartType,
    SavedTaskState, ServiceManager, ServiceRuntimeStatus, ServiceSnapshot, SettlePolicy,
    StandbyPurgeResult, StartupMode, StateStore, TelemetryManager, Win32TelemetryManager,
    WorkingSetTrimResult, TELEMETRY_TASKS,
};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("ramrelease_p4_{prefix}_{pid}_{id}"));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Clone)]
struct FakeService {
    status: ServiceRuntimeStatus,
    start_type: SavedStartType,
    delayed: bool,
    dependents: Vec<String>,
}

struct StatefulMockServices {
    services: RefCell<HashMap<String, FakeService>>,
    fail_start_for: Option<String>,
}

impl StatefulMockServices {
    fn new() -> Self {
        let mut map = HashMap::new();
        map.insert(
            "SysMain".to_string(),
            FakeService {
                status: ServiceRuntimeStatus::Running,
                start_type: SavedStartType::Automatic,
                delayed: true,
                dependents: Vec::new(),
            },
        );
        map.insert(
            "WSearch".to_string(),
            FakeService {
                status: ServiceRuntimeStatus::Running,
                start_type: SavedStartType::Automatic,
                delayed: false,
                dependents: Vec::new(),
            },
        );
        map.insert(
            "DiagTrack".to_string(),
            FakeService {
                status: ServiceRuntimeStatus::Stopped,
                start_type: SavedStartType::Manual,
                delayed: false,
                dependents: Vec::new(),
            },
        );
        map.insert(
            "WerSvc".to_string(),
            FakeService {
                status: ServiceRuntimeStatus::Stopped,
                start_type: SavedStartType::Manual,
                delayed: false,
                dependents: Vec::new(),
            },
        );
        Self {
            services: RefCell::new(map),
            fail_start_for: None,
        }
    }
}

impl ServiceManager for StatefulMockServices {
    fn query_service(&self, name: &str, profile_name: &str) -> Result<ServiceSnapshot> {
        let map = self.services.borrow();
        if let Some(svc) = map.get(name) {
            Ok(ServiceSnapshot {
                service_name: name.to_string(),
                display_name: name.to_string(),
                status: svc.status,
                start_type: Some(svc.start_type),
                delayed_auto_start: svc.delayed,
                was_running: svc.status == ServiceRuntimeStatus::Running,
                dependent_services: svc.dependents.clone(),
                timestamp: "2026-12-03T12:00:00Z".to_string(),
                profile_name: profile_name.to_string(),
                planned_action: String::new(),
                warning: String::new(),
            })
        } else {
            Ok(ServiceSnapshot {
                service_name: name.to_string(),
                display_name: String::new(),
                status: ServiceRuntimeStatus::NotFound,
                start_type: None,
                delayed_auto_start: false,
                was_running: false,
                dependent_services: Vec::new(),
                timestamp: "2026-12-03T12:00:00Z".to_string(),
                profile_name: profile_name.to_string(),
                planned_action: "skip".to_string(),
                warning: "service not found".to_string(),
            })
        }
    }

    fn stop_service(&self, name: &str, _force_dependents: bool) -> Result<Vec<String>> {
        let mut map = self.services.borrow_mut();
        if let Some(svc) = map.get_mut(name) {
            svc.status = ServiceRuntimeStatus::Stopped;
        }
        Ok(Vec::new())
    }

    fn start_service(&self, name: &str) -> Result<()> {
        if self.fail_start_for.as_deref() == Some(name) {
            return Err(AppError::Win32 {
                operation: format!("StartServiceW({name})"),
                code: 5,
                message: "Access is denied".to_string(),
            });
        }
        let mut map = self.services.borrow_mut();
        if let Some(svc) = map.get_mut(name) {
            svc.status = ServiceRuntimeStatus::Running;
        }
        Ok(())
    }

    fn set_startup_type(
        &self,
        name: &str,
        start_type: SavedStartType,
        delayed_auto_start: bool,
    ) -> Result<()> {
        let mut map = self.services.borrow_mut();
        if let Some(svc) = map.get_mut(name) {
            svc.start_type = start_type;
            svc.delayed = delayed_auto_start;
        }
        Ok(())
    }
}

struct StatefulMockTelemetry {
    tasks: RefCell<HashMap<String, bool>>,
    allow_telemetry: RefCell<Option<u32>>,
    fail_task_restore: RefCell<Option<String>>,
}

impl StatefulMockTelemetry {
    fn new(initial_reg: Option<u32>) -> Self {
        let mut tasks = HashMap::new();
        tasks.insert(TELEMETRY_TASKS[0].to_string(), true);
        tasks.insert(TELEMETRY_TASKS[1].to_string(), true);
        Self {
            tasks: RefCell::new(tasks),
            allow_telemetry: RefCell::new(initial_reg),
            fail_task_restore: RefCell::new(None),
        }
    }
}

impl TelemetryManager for StatefulMockTelemetry {
    fn query_task(&self, task_path: &str) -> Result<SavedTaskState> {
        ensure_allowed_telemetry_task(task_path)?;
        let tasks = self.tasks.borrow();
        let enabled = tasks.get(task_path).copied().unwrap_or(false);
        Ok(SavedTaskState {
            task_path: task_path.to_string(),
            was_enabled: enabled,
            existed: tasks.contains_key(task_path),
            timestamp: "2026-12-03T12:00:00Z".to_string(),
        })
    }

    fn set_task_enabled(&self, task_path: &str, enabled: bool) -> Result<()> {
        ensure_allowed_telemetry_task(task_path)?;
        if enabled && self.fail_task_restore.borrow().as_deref() == Some(task_path) {
            return Err(AppError::TaskScheduler {
                operation: "SetEnabled".to_string(),
                hresult: -2147024891,
                message: "Access denied".to_string(),
            });
        }
        let mut tasks = self.tasks.borrow_mut();
        tasks.insert(task_path.to_string(), enabled);
        Ok(())
    }

    fn query_allow_telemetry(&self) -> Result<SavedRegistryValue> {
        let val = *self.allow_telemetry.borrow();
        Ok(make_saved_registry_value(val.is_some(), val))
    }

    fn set_allow_telemetry_zero(&self) -> Result<()> {
        *self.allow_telemetry.borrow_mut() = Some(0);
        Ok(())
    }

    fn restore_allow_telemetry(&self, saved: &SavedRegistryValue) -> Result<()> {
        if saved.existed {
            *self.allow_telemetry.borrow_mut() = saved.previous_dword;
        } else {
            *self.allow_telemetry.borrow_mut() = None;
        }
        Ok(())
    }
}

struct MockMemoryReader;
impl MemoryReader for MockMemoryReader {
    fn snapshot(&self) -> Result<MemorySnapshot> {
        Ok(MemorySnapshot::from_bytes(
            16 * 1024 * 1024 * 1024,
            8 * 1024 * 1024 * 1024,
        ))
    }
}

struct MockMemoryCleaner;
impl MemoryCleaner for MockMemoryCleaner {
    fn trim_working_sets(&self) -> Result<WorkingSetTrimResult> {
        Ok(WorkingSetTrimResult {
            trimmed_processes: 100,
            failed_processes: 5,
        })
    }

    fn purge_standby_list(&self) -> Result<StandbyPurgeResult> {
        Ok(StandbyPurgeResult {
            attempted: true,
            nt_status: Some(0),
            nt_status_hex: Some("0x00000000".to_string()),
            ok: true,
        })
    }
}

struct MockPrivilegeProbe(bool);
impl PrivilegeProbe for MockPrivilegeProbe {
    fn is_elevated(&self) -> Result<bool> {
        Ok(self.0)
    }
}

#[test]
fn telemetry_task_allowlist_and_path_split_work() {
    assert!(ensure_allowed_telemetry_task(TELEMETRY_TASKS[0]).is_ok());
    assert!(ensure_allowed_telemetry_task(TELEMETRY_TASKS[2]).is_ok());
    assert!(ensure_allowed_telemetry_task(r"\Microsoft\Windows\Other\Task").is_err());

    let (folder, name) = split_task_path(TELEMETRY_TASKS[0]).expect("split valid task path");
    assert_eq!(folder, r"\Microsoft\Windows\Application Experience");
    assert_eq!(name, "Microsoft Compatibility Appraiser");
    assert!(split_task_path("NoSlash").is_err());
}

#[test]
fn telemetry_handles_win11_24h2_exp_variant_and_warns_only_when_all_variants_missing() {
    let tmp = TempDir::new("telemetry_variants");
    let paths = AppPaths::new(&tmp.path);
    let logger = Logger::new(paths.logs_dir());
    let config = Config {
        enable_telemetry_tweak: true,
        purge_standby: false,
        ..Config::default()
    };

    // Case 1: Only the Windows 11 24H2 `... Exp` task + Consolidator exist -> no missing warning
    let svc_mgr = StatefulMockServices::new();
    let tel_24h2 = StatefulMockTelemetry::new(None);
    {
        let mut map = tel_24h2.tasks.borrow_mut();
        map.remove(TELEMETRY_TASKS[0]);
        map.insert(TELEMETRY_TASKS[2].to_string(), true);
    }

    let apply_res = run_apply_with_policy(
        &config,
        &paths,
        SettlePolicy::immediate(),
        &svc_mgr,
        &tel_24h2,
        &MockMemoryReader,
        &MockMemoryCleaner,
        &MockPrivilegeProbe(true),
        &logger,
    )
    .expect("24h2 apply");
    assert!(apply_res.ok);
    assert!(
        apply_res.warnings.is_empty(),
        "unexpected warnings: {:?}",
        apply_res.warnings
    );
    assert!(!tel_24h2.tasks.borrow()[TELEMETRY_TASKS[2]]);

    let restore_res = run_restore(
        &config,
        &paths,
        &svc_mgr,
        &tel_24h2,
        &MockMemoryReader,
        &MockPrivilegeProbe(true),
        &logger,
    )
    .expect("24h2 restore");
    assert!(restore_res.ok);
    assert!(tel_24h2.tasks.borrow()[TELEMETRY_TASKS[2]]);

    // Case 2: Neither variant exists -> emits a missing-task warning cleanly
    let tel_missing = StatefulMockTelemetry::new(None);
    tel_missing.tasks.borrow_mut().remove(TELEMETRY_TASKS[0]);
    let missing_res = run_apply_with_policy(
        &config,
        &paths,
        SettlePolicy::immediate(),
        &svc_mgr,
        &tel_missing,
        &MockMemoryReader,
        &MockMemoryCleaner,
        &MockPrivilegeProbe(true),
        &logger,
    )
    .expect("missing apply");
    assert!(missing_res.ok);
    assert_eq!(missing_res.warnings.len(), 1);
    assert!(missing_res.warnings[0].contains("テレメトリタスクが見つかりません"));
}

#[test]
fn apply_requires_admin_and_roundtrips_services_and_telemetry_without_overwrite() {
    let tmp = TempDir::new("apply_restore");
    let paths = AppPaths::new(&tmp.path);
    let logger = Logger::new(paths.logs_dir());

    let svc_mgr = StatefulMockServices::new();
    let tel_mgr = StatefulMockTelemetry::new(None); // AllowTelemetry initially absent
    let config = Config {
        aggressive: true,
        service_startup_mode: StartupMode::Disabled,
        enable_telemetry_tweak: true,
        ..Config::default()
    };

    // Non-admin Apply must be rejected with nothing mutated
    let denied = run_apply_with_policy(
        &config,
        &paths,
        SettlePolicy::immediate(),
        &svc_mgr,
        &tel_mgr,
        &MockMemoryReader,
        &MockMemoryCleaner,
        &MockPrivilegeProbe(false),
        &logger,
    )
    .expect("rejected result");
    assert!(!denied.ok);
    assert!(!paths.state_path("default").exists());

    // First elevated Apply
    let first = run_apply_with_policy(
        &config,
        &paths,
        SettlePolicy::immediate(),
        &svc_mgr,
        &tel_mgr,
        &MockMemoryReader,
        &MockMemoryCleaner,
        &MockPrivilegeProbe(true),
        &logger,
    )
    .expect("first apply");
    assert!(first.ok);
    assert!(first.warnings.is_empty());
    assert_eq!(
        svc_mgr.services.borrow()["SysMain"].status,
        ServiceRuntimeStatus::Stopped
    );
    assert_eq!(
        svc_mgr.services.borrow()["SysMain"].start_type,
        SavedStartType::Disabled
    );
    assert!(!tel_mgr.tasks.borrow()[TELEMETRY_TASKS[0]]);
    assert_eq!(*tel_mgr.allow_telemetry.borrow(), Some(0));

    // Second elevated Apply must NOT overwrite saved original state!
    let second = run_apply_with_policy(
        &config,
        &paths,
        SettlePolicy::immediate(),
        &svc_mgr,
        &tel_mgr,
        &MockMemoryReader,
        &MockMemoryCleaner,
        &MockPrivilegeProbe(true),
        &logger,
    )
    .expect("second apply");
    assert!(second.ok);

    let saved = StateStore::load(&paths, "default").expect("load saved state");
    let saved_sysmain = saved
        .services
        .iter()
        .find(|s| s.service_name == "SysMain")
        .expect("SysMain saved");
    assert_eq!(saved_sysmain.start_type, SavedStartType::Automatic);
    assert!(saved_sysmain.delayed_auto_start);
    assert!(saved_sysmain.was_running);
    let saved_reg = saved.telemetry_registry.expect("registry saved");
    assert!(!saved_reg.existed);

    // Restore reverts both services AND telemetry, then deletes the state file
    let restored = run_restore(
        &config,
        &paths,
        &svc_mgr,
        &tel_mgr,
        &MockMemoryReader,
        &MockPrivilegeProbe(true),
        &logger,
    )
    .expect("restore");
    assert!(restored.ok);
    assert_eq!(restored.mode, OperationMode::Restore);
    assert!(restored.warnings.is_empty());

    let sysmain = &svc_mgr.services.borrow()["SysMain"];
    assert_eq!(sysmain.status, ServiceRuntimeStatus::Running);
    assert_eq!(sysmain.start_type, SavedStartType::Automatic);
    assert!(sysmain.delayed);
    assert!(tel_mgr.tasks.borrow()[TELEMETRY_TASKS[0]]);
    assert!(tel_mgr.tasks.borrow()[TELEMETRY_TASKS[1]]);
    assert_eq!(*tel_mgr.allow_telemetry.borrow(), None);
    assert!(!paths.state_path("default").exists());
}

#[test]
fn partial_restore_failure_retains_only_failed_items_and_reports_warnings() {
    let tmp = TempDir::new("partial_restore");
    let paths = AppPaths::new(&tmp.path);
    let logger = Logger::new(paths.logs_dir());

    let mut svc_mgr = StatefulMockServices::new();
    svc_mgr.fail_start_for = Some("WSearch".to_string());
    let tel_mgr = StatefulMockTelemetry::new(Some(1)); // AllowTelemetry originally 1

    let config = Config {
        enable_telemetry_tweak: true,
        ..Config::default()
    };

    run_apply_with_policy(
        &config,
        &paths,
        SettlePolicy::immediate(),
        &svc_mgr,
        &tel_mgr,
        &MockMemoryReader,
        &MockMemoryCleaner,
        &MockPrivilegeProbe(true),
        &logger,
    )
    .expect("apply");

    *tel_mgr.fail_task_restore.borrow_mut() = Some(TELEMETRY_TASKS[1].to_string());

    let restored = run_restore(
        &config,
        &paths,
        &svc_mgr,
        &tel_mgr,
        &MockMemoryReader,
        &MockPrivilegeProbe(true),
        &logger,
    )
    .expect("partial restore");

    assert!(restored.ok);
    assert_eq!(restored.warnings.len(), 2);
    // Registry restored to original value 1
    assert_eq!(*tel_mgr.allow_telemetry.borrow(), Some(1));

    // Only failed items remain in saved state
    let remaining = StateStore::load(&paths, "default").expect("load remaining state");
    assert_eq!(remaining.services.len(), 1);
    assert_eq!(remaining.services[0].service_name, "WSearch");
    assert_eq!(remaining.telemetry_tasks.len(), 1);
    assert_eq!(remaining.telemetry_tasks[0].task_path, TELEMETRY_TASKS[1]);
    assert!(remaining.telemetry_registry.is_none());
}

#[test]
fn win32_telemetry_readonly_queries_com_and_registry_and_blocks_disallowed_tasks() {
    let tel = Win32TelemetryManager;

    // Disallowed task path must be rejected immediately
    assert!(matches!(
        tel.query_task(r"\Microsoft\Windows\SomeOtherTask"),
        Err(AppError::Validation(_))
    ));
    assert!(matches!(
        tel.set_task_enabled(r"\Microsoft\Windows\SomeOtherTask", false),
        Err(AppError::Validation(_))
    ));

    // Read-only COM query of the two telemetry tasks on live Windows
    for &task_path in TELEMETRY_TASKS {
        let state = tel.query_task(task_path).expect("COM query_task");
        assert_eq!(state.task_path, task_path);
    }

    // Read-only Registry query of AllowTelemetry
    let reg = tel
        .query_allow_telemetry()
        .expect("HKLM AllowTelemetry query");
    assert_eq!(reg.value_name, "AllowTelemetry");
}
