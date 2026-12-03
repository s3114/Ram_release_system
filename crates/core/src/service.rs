use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::config::StartupMode;
use crate::error::{AppError, Result};
use crate::state::SavedStartType;

/// Runtime status of a Windows service.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum ServiceRuntimeStatus {
    Running,
    Stopped,
    Paused,
    StartPending,
    StopPending,
    PausePending,
    ContinuePending,
    NotFound,
    Unknown(u32),
}

impl ServiceRuntimeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "Running",
            Self::Stopped => "Stopped",
            Self::Paused => "Paused",
            Self::StartPending => "StartPending",
            Self::StopPending => "StopPending",
            Self::PausePending => "PausePending",
            Self::ContinuePending => "ContinuePending",
            Self::NotFound => "NotFound",
            Self::Unknown(_) => "Unknown",
        }
    }
}

/// Snapshot of a single Windows service evaluated during Status, DryRun, or Apply.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSnapshot {
    pub service_name: String,
    pub display_name: String,
    pub status: ServiceRuntimeStatus,
    pub start_type: Option<SavedStartType>,
    #[serde(default)]
    pub delayed_auto_start: bool,
    pub was_running: bool,
    #[serde(default)]
    pub dependent_services: Vec<String>,
    pub timestamp: String,
    pub profile_name: String,
    #[serde(default)]
    pub planned_action: String,
    #[serde(default)]
    pub warning: String,
}

/// Abstraction over Windows Service Control Manager operations.
pub trait ServiceManager {
    fn query_service(&self, name: &str, profile_name: &str) -> Result<ServiceSnapshot>;
    fn stop_service(&self, name: &str, force_dependents: bool) -> Result<Vec<String>>;
    fn start_service(&self, name: &str) -> Result<()>;
    fn set_startup_type(
        &self,
        name: &str,
        start_type: SavedStartType,
        delayed_auto_start: bool,
    ) -> Result<()>;
}

/// Abstraction for querying whether the current process has elevated administrator privileges.
pub trait PrivilegeProbe {
    fn is_elevated(&self) -> Result<bool>;
}

/// Live Windows token elevation probe.
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32PrivilegeProbe;

impl PrivilegeProbe for Win32PrivilegeProbe {
    fn is_elevated(&self) -> Result<bool> {
        query_current_process_elevated()
    }
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` is an owned Win32 HANDLE returned by `OpenProcessToken`.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn query_current_process_elevated() -> Result<bool> {
    let mut token = HANDLE::default();
    // SAFETY: `GetCurrentProcess()` returns a pseudo-handle valid for the current process, and `token` receives the opened handle.
    unsafe {
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).map_err(|err| {
            AppError::Win32 {
                operation: "OpenProcessToken".to_string(),
                code: err.code().0 as u32,
                message: err.message(),
            }
        })?;
    }
    let _guard = HandleGuard(token);

    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned_len: u32 = 0;
    let size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;

    // SAFETY: `token` is a valid TOKEN_QUERY handle and `elevation` is sized to receive `TOKEN_ELEVATION`.
    unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
            size,
            &mut returned_len,
        )
        .map_err(|err| AppError::Win32 {
            operation: "GetTokenInformation(TokenElevation)".to_string(),
            code: err.code().0 as u32,
            message: err.message(),
        })?;
    }

    Ok(elevation.TokenIsElevated != 0)
}

/// Evaluates planned Stop / Set startup type actions and dependent-service warnings for a snapshot.
pub fn evaluate_planned_action(
    snapshot: &mut ServiceSnapshot,
    target_mode: StartupMode,
    aggressive: bool,
) {
    if snapshot.status == ServiceRuntimeStatus::NotFound {
        if snapshot.planned_action.is_empty() {
            snapshot.planned_action = "skip".to_string();
        }
        if snapshot.warning.is_empty() {
            snapshot.warning = "service not found".to_string();
        }
        return;
    }

    let mut actions: Vec<String> = Vec::new();
    let has_dependents = !snapshot.dependent_services.is_empty();

    if snapshot.status == ServiceRuntimeStatus::Running {
        if has_dependents {
            snapshot.warning = format!(
                "running dependents: {}",
                snapshot.dependent_services.join(", ")
            );
            if aggressive {
                actions.push("Stop (Force dependents)".to_string());
            } else {
                actions.push("Stop skipped unless Aggressive".to_string());
            }
        } else {
            actions.push("Stop".to_string());
        }
    }

    let target_start = match target_mode {
        StartupMode::Manual => SavedStartType::Manual,
        StartupMode::Disabled => SavedStartType::Disabled,
    };

    if snapshot.start_type != Some(target_start) {
        actions.push(format!("Set {}", target_mode.as_str()));
    }

    if actions.is_empty() {
        snapshot.planned_action = "No change".to_string();
    } else {
        snapshot.planned_action = actions.join(" / ");
    }
}

/// Returns `true` when applying the given mode would actually stop or reconfigure the service.
pub fn is_change_candidate(
    snapshot: &ServiceSnapshot,
    target_mode: StartupMode,
    aggressive: bool,
) -> bool {
    if snapshot.status == ServiceRuntimeStatus::NotFound {
        return false;
    }

    let will_stop = snapshot.status == ServiceRuntimeStatus::Running
        && (snapshot.dependent_services.is_empty() || aggressive);

    let target_start = match target_mode {
        StartupMode::Manual => SavedStartType::Manual,
        StartupMode::Disabled => SavedStartType::Disabled,
    };
    let will_change_start = snapshot.start_type != Some(target_start);

    will_stop || will_change_start
}
