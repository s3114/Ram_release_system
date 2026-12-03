use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use ramrelease_core::{
    evaluate_planned_action, is_change_candidate, run_status_or_dry_run, AppError, AppPaths,
    Config, Logger, MemoryReader, MemorySnapshot, OperationMode, PrivilegeProbe, Result,
    SavedStartType, ServiceManager, ServiceRuntimeStatus, ServiceSnapshot, StartupMode,
    Win32MemoryReader, Win32PrivilegeProbe, Win32ServiceManager,
};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("ramrelease_p2_{prefix}_{pid}_{id}"));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct MockServiceManager {
    snapshots: HashMap<String, Result<ServiceSnapshot>>,
}

impl MockServiceManager {
    fn new() -> Self {
        Self {
            snapshots: HashMap::new(),
        }
    }

    fn insert_ok(&mut self, snap: ServiceSnapshot) {
        self.snapshots.insert(snap.service_name.clone(), Ok(snap));
    }

    fn insert_err(&mut self, name: &str, err: AppError) {
        self.snapshots.insert(name.to_string(), Err(err));
    }
}

impl ServiceManager for MockServiceManager {
    fn query_service(&self, name: &str, profile_name: &str) -> Result<ServiceSnapshot> {
        match self.snapshots.get(name) {
            Some(Ok(snap)) => Ok(snap.clone()),
            Some(Err(err)) => Err(AppError::Win32 {
                operation: "mock_query".to_string(),
                code: 5,
                message: err.user_message(),
            }),
            None => Ok(ServiceSnapshot {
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
            }),
        }
    }

    fn stop_service(&self, _name: &str, _force_dependents: bool) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    fn start_service(&self, _name: &str) -> Result<()> {
        Ok(())
    }

    fn set_startup_type(
        &self,
        _name: &str,
        _start_type: SavedStartType,
        _delayed_auto_start: bool,
    ) -> Result<()> {
        Ok(())
    }
}

struct MockMemoryReader;
impl MemoryReader for MockMemoryReader {
    fn snapshot(&self) -> Result<MemorySnapshot> {
        Ok(MemorySnapshot::from_bytes(
            16 * 1024 * 1024 * 1024,
            6 * 1024 * 1024 * 1024,
        ))
    }
}

struct MockPrivilegeProbe(bool);
impl PrivilegeProbe for MockPrivilegeProbe {
    fn is_elevated(&self) -> Result<bool> {
        Ok(self.0)
    }
}

fn make_snap(
    name: &str,
    status: ServiceRuntimeStatus,
    start_type: SavedStartType,
    dependents: Vec<&str>,
) -> ServiceSnapshot {
    ServiceSnapshot {
        service_name: name.to_string(),
        display_name: format!("{name} Display"),
        status,
        start_type: Some(start_type),
        delayed_auto_start: false,
        was_running: status == ServiceRuntimeStatus::Running,
        dependent_services: dependents.into_iter().map(String::from).collect(),
        timestamp: "2026-12-03T12:00:00Z".to_string(),
        profile_name: "default".to_string(),
        planned_action: String::new(),
        warning: String::new(),
    }
}

#[test]
fn planned_action_handles_dependents_and_aggressive_modes() {
    let mut non_agg = make_snap(
        "WSearch",
        ServiceRuntimeStatus::Running,
        SavedStartType::Manual,
        vec!["DependentSvc"],
    );
    evaluate_planned_action(&mut non_agg, StartupMode::Manual, false);
    assert_eq!(non_agg.planned_action, "Stop skipped unless Aggressive");
    assert!(non_agg.warning.contains("DependentSvc"));
    assert!(!is_change_candidate(&non_agg, StartupMode::Manual, false));

    let mut agg = make_snap(
        "WSearch",
        ServiceRuntimeStatus::Running,
        SavedStartType::Automatic,
        vec!["DependentSvc"],
    );
    evaluate_planned_action(&mut agg, StartupMode::Disabled, true);
    assert_eq!(agg.planned_action, "Stop (Force dependents) / Set Disabled");
    assert!(is_change_candidate(&agg, StartupMode::Disabled, true));

    let mut idle = make_snap(
        "WerSvc",
        ServiceRuntimeStatus::Stopped,
        SavedStartType::Manual,
        vec![],
    );
    evaluate_planned_action(&mut idle, StartupMode::Manual, false);
    assert_eq!(idle.planned_action, "No change");
    assert!(!is_change_candidate(&idle, StartupMode::Manual, false));
}

#[test]
fn dry_run_and_status_evaluate_mock_services_and_surface_errors_as_warnings() {
    let tmp = TempDir::new("dryrun");
    let paths = AppPaths::new(&tmp.path);
    let logger = Logger::new(paths.logs_dir());

    let mut mgr = MockServiceManager::new();
    mgr.insert_ok(make_snap(
        "SysMain",
        ServiceRuntimeStatus::Running,
        SavedStartType::Automatic,
        vec![],
    ));
    mgr.insert_ok(make_snap(
        "WSearch",
        ServiceRuntimeStatus::Stopped,
        SavedStartType::Manual,
        vec![],
    ));
    mgr.insert_err("DiagTrack", AppError::State("access denied".to_string()));
    // WerSvc intentionally omitted -> NotFound

    let config = Config::default();
    let res = run_status_or_dry_run(
        OperationMode::DryRun,
        &config,
        &mgr,
        &MockMemoryReader,
        &MockPrivilegeProbe(false),
        &logger,
    )
    .expect("dry run succeeds");

    assert!(res.ok);
    assert!(!res.admin);
    assert_eq!(res.mode, OperationMode::DryRun);
    assert_eq!(res.services.len(), 3); // SysMain, WSearch, WerSvc(NotFound); DiagTrack failed query -> warning
    assert_eq!(res.services[0].planned_action, "Stop / Set Manual");
    assert_eq!(res.services[1].planned_action, "No change");
    assert_eq!(res.services[2].status, ServiceRuntimeStatus::NotFound);
    assert!(res.warnings.iter().any(|w| w.contains("DiagTrack")));
    assert_eq!(
        res.memory.as_ref().expect("memory present").after.total_mb,
        16384.0
    );

    let logs = logger.read_recent(10).expect("read logs");
    assert_eq!(logs.len(), 2);
}

#[test]
fn win32_readonly_smoke_queries_memory_privilege_and_scm_safely() {
    let mem = Win32MemoryReader.snapshot().expect("GlobalMemoryStatusEx");
    assert!(mem.total_mb > 0.0);
    assert!(mem.free_mb > 0.0);

    let _elevated = Win32PrivilegeProbe
        .is_elevated()
        .expect("TokenElevation probe");

    let scm = Win32ServiceManager;
    let missing = scm
        .query_service("RamReleaseNonExistentSvc_12345", "default")
        .expect("query missing service");
    assert_eq!(missing.status, ServiceRuntimeStatus::NotFound);

    // Query a standard read-only service present on Windows 10/11
    let sysmain = scm
        .query_service("SysMain", "default")
        .expect("query SysMain");
    assert_eq!(sysmain.service_name, "SysMain");

    // Forbidden services must be rejected before touching SCM for mutation
    assert!(matches!(
        scm.stop_service("RpcSs", false),
        Err(AppError::Validation(_))
    ));
    assert!(matches!(
        scm.set_startup_type("WinDefend", SavedStartType::Manual, false),
        Err(AppError::Validation(_))
    ));
}
