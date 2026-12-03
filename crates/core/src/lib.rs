pub mod acl;
pub mod config;
pub mod controller;
pub mod error;
pub mod helper_protocol;
pub mod logging;
pub mod memory;
pub mod paths;
pub mod selection;
pub mod service;
pub mod state;
pub mod task_scheduler;
pub mod telemetry;
pub mod win32_service;
pub mod win32_telemetry;

pub use acl::{
    apply_program_data_acl, apply_sddl_acl, is_secure_helper_location, PROGRAM_DATA_SDDL,
};
pub use config::{Config, StartupMode};
pub use controller::{
    run_apply, run_apply_with_policy, run_restore, run_status_or_dry_run, ControllerResult,
    OperationMode,
};
pub use error::{AppError, Result};
pub use helper_protocol::{
    consume_pending_config, parse_helper_cli_args, read_last_result, write_last_result,
    write_pending_config, HelperCommand,
};
pub use logging::{LogEntry, LogLevel, Logger};
pub use memory::{
    enable_profile_single_process_privilege, format_ntstatus_hex, run_memory_cleanup,
    run_memory_cleanup_with_policy, MemoryCleaner, MemoryOperationResult, MemoryReader,
    MemorySnapshot, SettlePolicy, StandbyPurgeResult, Win32MemoryCleaner, Win32MemoryReader,
    WorkingSetTrimResult, STATUS_PRIVILEGE_NOT_HELD,
};
pub use paths::AppPaths;
pub use selection::{
    is_allowed_service, is_forbidden_service, select_target_services, validate_change_count,
    FORBIDDEN_SERVICES, MAX_SERVICE_CHANGES, OPTIONAL_SERVICES, SAFE_SERVICES,
};
pub use service::{
    evaluate_planned_action, is_change_candidate, PrivilegeProbe, ServiceManager,
    ServiceRuntimeStatus, ServiceSnapshot, Win32PrivilegeProbe,
};
pub use state::{
    SavedRegistryValue, SavedServiceState, SavedStartType, SavedState, SavedTaskState, StateStore,
};
pub use task_scheduler::{
    HelperTaskClient, Win32HelperTaskClient, HELPER_TASK_FOLDER, HELPER_TASK_FULL_PATH,
    HELPER_TASK_NAME,
};
pub use telemetry::{
    ensure_allowed_telemetry_task, make_saved_registry_value, split_task_path, TelemetryManager,
    TELEMETRY_REG_KEY_DISPLAY, TELEMETRY_REG_SUBKEY, TELEMETRY_REG_VALUE_NAME, TELEMETRY_TASKS,
    TELEMETRY_TASK_GROUPS,
};
pub use win32_service::Win32ServiceManager;
pub use win32_telemetry::Win32TelemetryManager;
