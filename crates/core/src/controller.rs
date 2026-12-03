use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::Config;
use crate::error::Result;
use crate::logging::{now_rfc3339, LogLevel, Logger};
use crate::memory::{MemoryOperationResult, MemoryReader};
use crate::selection::{select_target_services, validate_change_count, MAX_SERVICE_CHANGES};
use crate::service::{
    evaluate_planned_action, is_change_candidate, PrivilegeProbe, ServiceManager, ServiceSnapshot,
};

/// Controller operation mode.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum OperationMode {
    Status,
    DryRun,
    Apply,
    Restore,
}

impl OperationMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Status => "Status",
            Self::DryRun => "DryRun",
            Self::Apply => "Apply",
            Self::Restore => "Restore",
        }
    }
}

/// Structured result returned by Status, DryRun, Apply, and Restore operations.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ControllerResult {
    pub ok: bool,
    pub error: String,
    pub mode: OperationMode,
    pub profile_name: String,
    pub timestamp: String,
    pub admin: bool,
    pub services: Vec<ServiceSnapshot>,
    pub warnings: Vec<String>,
    pub memory: Option<MemoryOperationResult>,
    pub summary: String,
    pub message: String,
}

/// Evaluates current service statuses and planned actions without modifying system state.
pub fn run_status_or_dry_run(
    mode: OperationMode,
    config: &Config,
    service_mgr: &dyn ServiceManager,
    memory_reader: &dyn MemoryReader,
    privilege_probe: &dyn PrivilegeProbe,
    logger: &Logger,
) -> Result<ControllerResult> {
    let normalized = config.clone().normalize();
    let admin = privilege_probe.is_elevated()?;
    let targets = select_target_services(&normalized);

    let mut services = Vec::with_capacity(targets.len());
    let mut warnings = Vec::new();
    let mut change_candidates = 0usize;

    for name in targets {
        match service_mgr.query_service(name, &normalized.profile_name) {
            Ok(mut snapshot) => {
                evaluate_planned_action(
                    &mut snapshot,
                    normalized.service_startup_mode,
                    normalized.aggressive,
                );
                if is_change_candidate(
                    &snapshot,
                    normalized.service_startup_mode,
                    normalized.aggressive,
                ) {
                    change_candidates += 1;
                }
                if !snapshot.warning.is_empty() {
                    warnings.push(format!("{}: {}", snapshot.service_name, snapshot.warning));
                }
                services.push(snapshot);
            }
            Err(err) => {
                let msg = format!("{name}: {}", err.user_message());
                warnings.push(msg.clone());
                let _ = logger.write(
                    LogLevel::Warn,
                    "service query failed",
                    json!({ "serviceName": name, "error": msg }),
                );
            }
        }
    }

    if let Err(err) = validate_change_count(change_candidates) {
        warnings.push(format!(
            "変更候補数が上限 ({MAX_SERVICE_CHANGES}) を超えています: {}",
            err.user_message()
        ));
    }

    let memory_snapshot = memory_reader.snapshot()?;
    let memory = Some(MemoryOperationResult {
        before: None,
        after: memory_snapshot,
        freed_mb: 0.0,
        warnings: Vec::new(),
    });

    let summary = format!(
        "{} services evaluated ({change_candidates} change candidates)",
        services.len()
    );
    let message = match mode {
        OperationMode::DryRun => "Dry run completed.".to_string(),
        OperationMode::Status => "Status completed.".to_string(),
        _ => format!("{} completed.", mode.as_str()),
    };

    logger.write(
        LogLevel::Info,
        format!("{} completed", mode.as_str()),
        json!({
            "profileName": normalized.profile_name,
            "count": services.len(),
            "changeCandidates": change_candidates,
            "admin": admin,
        }),
    )?;

    Ok(ControllerResult {
        ok: true,
        error: String::new(),
        mode,
        profile_name: normalized.profile_name,
        timestamp: now_rfc3339(),
        admin,
        services,
        warnings,
        memory,
        summary,
        message,
    })
}
