pub mod config;
pub mod controller;
pub mod error;
pub mod logging;
pub mod memory;
pub mod paths;
pub mod selection;
pub mod service;
pub mod state;
pub mod win32_service;

pub use config::{Config, StartupMode};
pub use controller::{run_status_or_dry_run, ControllerResult, OperationMode};
pub use error::{AppError, Result};
pub use logging::{LogEntry, LogLevel, Logger};
pub use memory::{MemoryOperationResult, MemoryReader, MemorySnapshot, Win32MemoryReader};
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
pub use win32_service::Win32ServiceManager;
