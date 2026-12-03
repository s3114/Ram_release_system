use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use ramrelease_core::logging::MAX_UI_LOG_ENTRIES;
use ramrelease_core::{
    is_allowed_service, is_forbidden_service, select_target_services, validate_change_count,
    AppError, AppPaths, Config, LogLevel, Logger, SavedRegistryValue, SavedServiceState,
    SavedStartType, SavedState, SavedTaskState, StartupMode, StateStore, FORBIDDEN_SERVICES,
    MAX_SERVICE_CHANGES,
};
use serde_json::json;
use time::macros::datetime;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("ramrelease_test_{prefix}_{pid}_{id}"));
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
fn config_defaults_match_specification() {
    let cfg = Config::default();
    assert_eq!(cfg.profile_name, "default");
    assert_eq!(cfg.service_startup_mode, StartupMode::Manual);
    assert!(!cfg.aggressive);
    assert!(!cfg.include_print_spooler);
    assert!(!cfg.include_windows_time);
    assert!(!cfg.include_font_cache);
    assert!(!cfg.include_windows_update);
    assert!(!cfg.include_wecsvc);
    assert!(!cfg.include_diag_svc);
    assert!(!cfg.enable_telemetry_tweak);
    assert!(cfg.purge_standby);
    assert!(!cfg.autostart);
}

#[test]
fn config_clamps_disabled_without_aggressive_and_sanitizes_profile() {
    let cfg = Config {
        profile_name: "  ../../bad/profile*name  ".to_string(),
        service_startup_mode: StartupMode::Disabled,
        aggressive: false,
        ..Config::default()
    }
    .normalize();

    assert_eq!(cfg.service_startup_mode, StartupMode::Manual);
    assert!(!cfg.profile_name.contains('/'));
    assert!(!cfg.profile_name.contains('*'));

    let dots_only = Config {
        profile_name: "...".to_string(),
        ..Config::default()
    }
    .normalize();
    assert_eq!(dots_only.profile_name, "default");

    let aggressive_cfg = Config {
        service_startup_mode: StartupMode::Disabled,
        aggressive: true,
        ..Config::default()
    }
    .normalize();
    assert_eq!(aggressive_cfg.service_startup_mode, StartupMode::Disabled);
}

#[test]
fn config_load_rounds_invalid_json_values_and_handles_missing_or_corrupt_files() {
    let tmp = TempDir::new("config");
    let paths = AppPaths::new(&tmp.path);

    // Missing file returns default
    let missing = Config::load(&paths).expect("missing config should return default");
    assert_eq!(missing, Config::default());

    // Invalid startup mode string + aggressive=false rounds safely
    fs::write(
        paths.config_path(),
        r#"{
            "profileName": "work",
            "serviceStartupMode": "Boot",
            "aggressive": false,
            "purgeStandby": false
        }"#,
    )
    .expect("write config");
    let loaded = Config::load(&paths).expect("load config");
    assert_eq!(loaded.profile_name, "work");
    assert_eq!(loaded.service_startup_mode, StartupMode::Manual);
    assert!(!loaded.purge_standby);

    // Corrupted JSON falls back safely
    fs::write(paths.config_path(), "{ not valid json").expect("write corrupt config");
    let fallback = Config::load(&paths).expect("corrupt config should fall back");
    assert_eq!(fallback, Config::default());

    // Save & reload roundtrip
    let custom = Config {
        profile_name: "gaming".to_string(),
        aggressive: true,
        service_startup_mode: StartupMode::Disabled,
        include_windows_update: true,
        autostart: true,
        ..Config::default()
    };
    let saved = custom.save(&paths).expect("save config");
    let reloaded = Config::load(&paths).expect("reload config");
    assert_eq!(saved, reloaded);
}

#[test]
fn service_selection_respects_defaults_and_never_auto_adds_wuauserv_on_aggressive() {
    let base = Config::default();
    assert_eq!(
        select_target_services(&base),
        vec!["SysMain", "WSearch", "DiagTrack", "WerSvc"]
    );

    // Legacy bug regression check: aggressive alone must NOT add wuauserv, Wecsvc, or DiagSvc
    let aggressive_only = Config {
        aggressive: true,
        ..Config::default()
    };
    assert_eq!(
        select_target_services(&aggressive_only),
        vec!["SysMain", "WSearch", "DiagTrack", "WerSvc"]
    );

    // Individual opt-ins add only what was explicitly checked
    let explicit = Config {
        include_print_spooler: true,
        include_windows_update: true,
        include_diag_svc: true,
        ..Config::default()
    };
    assert_eq!(
        select_target_services(&explicit),
        vec![
            "SysMain",
            "WSearch",
            "DiagTrack",
            "WerSvc",
            "Spooler",
            "wuauserv",
            "DiagSvc"
        ]
    );
}

#[test]
fn forbidden_list_and_allowlist_and_change_limit_enforced() {
    assert_eq!(FORBIDDEN_SERVICES.len(), 9);
    for svc in FORBIDDEN_SERVICES {
        assert!(is_forbidden_service(svc));
        assert!(is_forbidden_service(&svc.to_ascii_lowercase()));
        assert!(!is_allowed_service(svc));
    }

    assert!(is_allowed_service("sysmain"));
    assert!(is_allowed_service("wuauserv"));
    assert!(!is_allowed_service("StorageService"));
    assert!(!is_allowed_service("UnknownService"));

    assert!(validate_change_count(0).is_ok());
    assert!(validate_change_count(MAX_SERVICE_CHANGES).is_ok());
    let over = validate_change_count(MAX_SERVICE_CHANGES + 1);
    assert!(matches!(over, Err(AppError::Validation(_))));
}

#[test]
fn saved_state_never_overwrites_original_values_and_deletes_when_empty() {
    let tmp = TempDir::new("state");
    let paths = AppPaths::new(&tmp.path);

    let mut state = StateStore::load(&paths, "default").expect("load empty state");
    assert!(state.is_empty());

    // First Apply records original values
    state.merge_services(vec![
        SavedServiceState {
            service_name: "WSearch".to_string(),
            status: "Running".to_string(),
            start_type: SavedStartType::Automatic,
            delayed_auto_start: true,
            was_running: true,
            timestamp: "2026-12-03T10:00:00+09:00".to_string(),
            profile_name: "default".to_string(),
        },
        SavedServiceState {
            service_name: "SysMain".to_string(),
            status: "Stopped".to_string(),
            start_type: SavedStartType::Manual,
            delayed_auto_start: false,
            was_running: false,
            timestamp: "2026-12-03T10:00:00+09:00".to_string(),
            profile_name: "default".to_string(),
        },
    ]);
    state.merge_telemetry_tasks(vec![SavedTaskState {
        task_path: r"\Microsoft\Windows\Application Experience\Microsoft Compatibility Appraiser"
            .to_string(),
        was_enabled: true,
        existed: true,
        timestamp: "2026-12-03T10:00:00+09:00".to_string(),
    }]);
    state.set_telemetry_registry_if_absent(SavedRegistryValue {
        key_path: r"HKLM\SOFTWARE\Policies\Microsoft\Windows\DataCollection".to_string(),
        value_name: "AllowTelemetry".to_string(),
        existed: false,
        previous_dword: None,
        timestamp: "2026-12-03T10:00:00+09:00".to_string(),
    });

    StateStore::save(&paths, "default", &state).expect("save initial state");
    assert!(paths.state_path("default").exists());

    // Second Apply attempts to save modified (Manual/Stopped) WSearch + a new service FontCache
    let mut reloaded = StateStore::load(&paths, "default").expect("reload state");
    reloaded.merge_services(vec![
        SavedServiceState {
            service_name: "wsearch".to_string(), // case-insensitive match
            status: "Stopped".to_string(),
            start_type: SavedStartType::Manual,
            delayed_auto_start: false,
            was_running: false,
            timestamp: "2026-12-03T11:00:00+09:00".to_string(),
            profile_name: "default".to_string(),
        },
        SavedServiceState {
            service_name: "FontCache".to_string(),
            status: "Running".to_string(),
            start_type: SavedStartType::Automatic,
            delayed_auto_start: false,
            was_running: true,
            timestamp: "2026-12-03T11:00:00+09:00".to_string(),
            profile_name: "default".to_string(),
        },
    ]);
    reloaded.set_telemetry_registry_if_absent(SavedRegistryValue {
        key_path: r"HKLM\SOFTWARE\Policies\Microsoft\Windows\DataCollection".to_string(),
        value_name: "AllowTelemetry".to_string(),
        existed: true,
        previous_dword: Some(0),
        timestamp: "2026-12-03T11:00:00+09:00".to_string(),
    });

    assert_eq!(reloaded.services.len(), 3);
    let wsearch = reloaded
        .services
        .iter()
        .find(|s| s.service_name == "WSearch")
        .expect("WSearch preserved");
    assert_eq!(wsearch.start_type, SavedStartType::Automatic);
    assert!(wsearch.delayed_auto_start);
    assert!(wsearch.was_running);

    let reg = reloaded
        .telemetry_registry
        .as_ref()
        .expect("registry preserved");
    assert!(!reg.existed);
    assert_eq!(reg.previous_dword, None);

    // Partial restore removes only restored items
    reloaded.remove_restored_service("WSearch");
    StateStore::save(&paths, "default", &reloaded).expect("save partial restore");
    let after_partial = StateStore::load(&paths, "default").expect("reload partial");
    assert_eq!(after_partial.services.len(), 2);

    // Full restore clears everything and removes the state file
    let mut final_state = after_partial;
    final_state.remove_restored_service("SysMain");
    final_state.remove_restored_service("FontCache");
    final_state.remove_restored_task(
        r"\Microsoft\Windows\Application Experience\Microsoft Compatibility Appraiser",
    );
    final_state.clear_restored_registry();
    assert!(final_state.is_empty());
    StateStore::save(&paths, "default", &final_state).expect("remove empty state");
    assert!(!paths.state_path("default").exists());
}

#[test]
fn corrupted_state_file_returns_error_instead_of_silently_resetting() {
    let tmp = TempDir::new("state_corrupt");
    let paths = AppPaths::new(&tmp.path);
    fs::write(paths.state_path("default"), "{corrupted").expect("write corrupt state");

    let res = StateStore::load(&paths, "default");
    assert!(matches!(res, Err(AppError::Json { .. })));
}

#[test]
fn logger_writes_log_and_jsonl_and_caps_recent_reads_at_2000() {
    let tmp = TempDir::new("logs");
    let paths = AppPaths::new(&tmp.path);
    let logger = Logger::new(paths.logs_dir());

    let day1 = datetime!(2026-12-02 23:59:00 +09:00);
    let day2 = datetime!(2026-12-03 00:05:00 +09:00);

    logger
        .write_at(day1, LogLevel::Info, "first", json!({"count": 1}))
        .expect("write day1");
    logger
        .write_at(
            day2,
            LogLevel::Warn,
            "second",
            json!({"service": "WSearch"}),
        )
        .expect("write day2");

    let log_text =
        fs::read_to_string(paths.logs_dir().join("controller-20261202.log")).expect("read .log");
    assert!(log_text.contains("[info] first {\"count\":1}"));

    let recent = logger.read_recent(100).expect("read recent");
    assert_eq!(recent.len(), 2);
    assert_eq!(recent[0].message, "first");
    assert_eq!(recent[1].message, "second");

    // Verify 2000 entry cap
    let mut bulk = String::new();
    for idx in 0..2100 {
        bulk.push_str(&format!(
            r#"{{"timestamp":"2026-12-04T00:00:00Z","level":"info","message":"msg-{idx}","meta":{{}}}}"#
        ));
        bulk.push('\n');
    }
    fs::write(paths.logs_dir().join("controller-20261204.jsonl"), bulk).expect("write bulk jsonl");

    let capped = logger
        .read_recent(5000)
        .expect("read capped recent entries");
    assert_eq!(capped.len(), MAX_UI_LOG_ENTRIES);
    assert_eq!(capped[0].message, "msg-100");
    assert_eq!(capped[MAX_UI_LOG_ENTRIES - 1].message, "msg-2099");
}

#[test]
fn saved_state_is_cleanly_constructed_with_sanitized_profile() {
    let state = SavedState::new("my/profile");
    assert_eq!(state.profile_name, "my_profile");
}
