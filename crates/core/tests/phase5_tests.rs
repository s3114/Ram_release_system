use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use ramrelease_core::{
    apply_sddl_acl, consume_pending_config, is_secure_helper_location, parse_helper_cli_args,
    read_last_result, write_last_result, write_pending_config, AppError, AppPaths, Config,
    ControllerResult, HelperCommand, HelperTaskClient, OperationMode, StartupMode,
    Win32HelperTaskClient, PROGRAM_DATA_SDDL,
};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("ramrelease_p5_{prefix}_{pid}_{id}"));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn helper_cli_accepts_only_single_fixed_enum_command() {
    assert_eq!(
        parse_helper_cli_args(["apply"]).expect("apply"),
        HelperCommand::Apply
    );
    assert_eq!(
        parse_helper_cli_args(["restore"]).expect("restore"),
        HelperCommand::Restore
    );
    assert_eq!(
        parse_helper_cli_args(["status"]).expect("status"),
        HelperCommand::Status
    );
    assert_eq!(
        parse_helper_cli_args(["dryrun"]).expect("dryrun"),
        HelperCommand::DryRun
    );
    assert_eq!(
        parse_helper_cli_args(["save-config"]).expect("save-config"),
        HelperCommand::SaveConfig
    );
    assert_eq!(
        parse_helper_cli_args(["register-task"]).expect("register-task"),
        HelperCommand::RegisterTask
    );
    assert_eq!(
        parse_helper_cli_args(["unregister-task"]).expect("unregister-task"),
        HelperCommand::UnregisterTask
    );
    assert_eq!(
        parse_helper_cli_args(["init-acl"]).expect("init-acl"),
        HelperCommand::InitAcl
    );

    // Reject empty, extra args, flags, paths, or service names
    assert!(matches!(
        parse_helper_cli_args::<[&str; 0], &str>([]),
        Err(AppError::Validation(_))
    ));
    assert!(matches!(
        parse_helper_cli_args(["apply", "RpcSs"]),
        Err(AppError::Validation(_))
    ));
    assert!(matches!(
        parse_helper_cli_args(["--service=SysMain"]),
        Err(AppError::Validation(_))
    ));
    assert!(matches!(
        parse_helper_cli_args([r"C:\evil.exe"]),
        Err(AppError::Validation(_))
    ));

    assert!(HelperCommand::Apply.is_scheduled_runtime_command());
    assert!(HelperCommand::SaveConfig.is_scheduled_runtime_command());
    assert!(!HelperCommand::RegisterTask.is_scheduled_runtime_command());
}

#[test]
fn pending_config_and_last_result_roundtrip_normalizes_and_consumes_file() {
    let tmp = TempDir::new("protocol");
    let paths = AppPaths::new(&tmp.path);
    let pending_path = tmp.path.join("pending-config.json");

    let unsafe_cfg = Config {
        profile_name: "../evil".to_string(),
        aggressive: false,
        service_startup_mode: StartupMode::Disabled, // must clamp to Manual
        include_windows_update: true,
        ..Config::default()
    };

    write_pending_config(&pending_path, &unsafe_cfg).expect("write pending");
    assert!(pending_path.exists());

    let consumed = consume_pending_config(&pending_path).expect("consume pending");
    assert!(!pending_path.exists());
    assert_eq!(consumed.service_startup_mode, StartupMode::Manual);
    assert!(!consumed.profile_name.contains('/'));

    let result = ControllerResult {
        ok: true,
        error: String::new(),
        mode: OperationMode::Apply,
        profile_name: "default".to_string(),
        timestamp: "2026-12-03T20:00:00+09:00".to_string(),
        admin: true,
        services: Vec::new(),
        warnings: Vec::new(),
        memory: None,
        summary: "done".to_string(),
        message: "ok".to_string(),
    };

    assert!(read_last_result(&paths)
        .expect("none before write")
        .is_none());
    write_last_result(&paths, &result).expect("write last result");
    let loaded = read_last_result(&paths)
        .expect("read last result")
        .expect("present");
    assert_eq!(loaded, result);
}

#[test]
fn acl_and_secure_helper_location_checks_work() {
    let tmp = TempDir::new("acl");
    let sub = tmp.path.join("locked");
    fs::create_dir_all(&sub).expect("create temp subdir");

    // Current user owns the temp dir, so applying an SDDL granting current/users/admins succeeds
    // or verify `is_secure_helper_location` accurately flags Program Files vs dev target dir.
    assert!(!is_secure_helper_location(
        &sub.join("ramrelease-helper.exe")
    ));
    if let Ok(pf) = std::env::var("ProgramFiles") {
        let secure = PathBuf::from(pf)
            .join("RamRelease")
            .join("ramrelease-helper.exe");
        assert!(is_secure_helper_location(&secure));
    }

    // Apply a user-safe SDDL on the temp directory (Users + current owner) to verify Win32 ACL call works;
    // PROGRAM_DATA_SDDL itself requires elevation when removing inherited user write access on ProgramData.
    apply_sddl_acl(&sub, "D:(A;OICI;FA;;;WD)").expect("SetNamedSecurityInfoW succeeds");
    assert!(PROGRAM_DATA_SDDL.contains("(A;OICI;FRFX;;;BU)"));
}

#[test]
fn win32_task_scheduler_readonly_query_and_validation_work() {
    let client = Win32HelperTaskClient;
    let first = client
        .is_registered()
        .expect("Task Scheduler COM query works");
    let second = client
        .is_registered()
        .expect("Repeated Task Scheduler COM query works");
    assert_eq!(first, second);

    // Registration command must never be run via RunEx
    assert!(matches!(
        client.run_helper_and_wait(
            HelperCommand::RegisterTask,
            std::time::Duration::from_secs(1)
        ),
        Err(AppError::Validation(_))
    ));
}

#[test]
#[ignore = "requires installed \\RamRelease\\Helper scheduled task"]
fn live_helper_status_wait_completes_without_timeout() {
    let client = Win32HelperTaskClient;
    assert!(
        client.is_registered().expect("query task"),
        "\\RamRelease\\Helper must be installed before running this ignored test"
    );

    let start = std::time::Instant::now();
    let exit_code = client
        .run_helper_and_wait(HelperCommand::Status, std::time::Duration::from_secs(5))
        .expect("Helper status should finish without timing out");
    let elapsed = start.elapsed();

    assert_eq!(exit_code, 0);
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "expected helper status wait under 5s, got {elapsed:?}"
    );
}
