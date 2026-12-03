use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::{Config, StartupMode};
use crate::error::Result;
use crate::logging::{now_rfc3339, LogLevel, Logger};
use crate::memory::{
    run_memory_cleanup_with_policy, MemoryCleaner, MemoryOperationResult, MemoryReader,
    SettlePolicy,
};
use crate::paths::AppPaths;
use crate::selection::{
    is_allowed_service, select_target_services, validate_change_count, MAX_SERVICE_CHANGES,
};
use crate::service::{
    evaluate_planned_action, is_change_candidate, PrivilegeProbe, ServiceManager,
    ServiceRuntimeStatus, ServiceSnapshot,
};
use crate::state::{SavedServiceState, SavedStartType, StateStore};
use crate::telemetry::{TelemetryManager, TELEMETRY_TASK_GROUPS};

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
    let (services, mut warnings, change_candidates) =
        evaluate_targets(&normalized, service_mgr, logger);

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
        working_set: None,
        standby_list: None,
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

/// Applies service optimizations, optional telemetry tweaks, and memory cleanup using default settle timing.
#[allow(clippy::too_many_arguments)]
pub fn run_apply(
    config: &Config,
    paths: &AppPaths,
    service_mgr: &dyn ServiceManager,
    telemetry_mgr: &dyn TelemetryManager,
    memory_reader: &dyn MemoryReader,
    memory_cleaner: &dyn MemoryCleaner,
    privilege_probe: &dyn PrivilegeProbe,
    logger: &Logger,
) -> Result<ControllerResult> {
    run_apply_with_policy(
        config,
        paths,
        SettlePolicy::default(),
        service_mgr,
        telemetry_mgr,
        memory_reader,
        memory_cleaner,
        privilege_probe,
        logger,
    )
}

/// Same as `run_apply` with an explicit `SettlePolicy` (for deterministic testing).
#[allow(clippy::too_many_arguments)]
pub fn run_apply_with_policy(
    config: &Config,
    paths: &AppPaths,
    settle_policy: SettlePolicy,
    service_mgr: &dyn ServiceManager,
    telemetry_mgr: &dyn TelemetryManager,
    memory_reader: &dyn MemoryReader,
    memory_cleaner: &dyn MemoryCleaner,
    privilege_probe: &dyn PrivilegeProbe,
    logger: &Logger,
) -> Result<ControllerResult> {
    let normalized = config.clone().normalize();
    let admin = privilege_probe.is_elevated()?;
    let (mut services, mut warnings, change_candidates) =
        evaluate_targets(&normalized, service_mgr, logger);

    if !admin {
        let msg = "管理者権限が必要です。".to_string();
        let _ = logger.write(
            LogLevel::Error,
            "Apply rejected",
            json!({ "reason": "not admin", "profileName": normalized.profile_name }),
        );
        return Ok(rejected_result(
            OperationMode::Apply,
            &normalized.profile_name,
            false,
            services,
            warnings,
            msg,
        ));
    }

    if let Err(err) = validate_change_count(change_candidates) {
        let msg = err.user_message();
        let _ = logger.write(
            LogLevel::Error,
            "Apply rejected",
            json!({ "reason": "too many changes", "count": change_candidates }),
        );
        return Ok(rejected_result(
            OperationMode::Apply,
            &normalized.profile_name,
            true,
            services,
            warnings,
            msg,
        ));
    }

    // 1. Persist original state before mutating anything (never overwrite already-saved entries).
    let mut state = StateStore::load(paths, &normalized.profile_name)?;
    let now = now_rfc3339();
    let new_service_states: Vec<SavedServiceState> = services
        .iter()
        .filter(|s| s.status != ServiceRuntimeStatus::NotFound)
        .filter_map(|s| {
            s.start_type.map(|start_type| SavedServiceState {
                service_name: s.service_name.clone(),
                status: s.status.as_str().to_string(),
                start_type,
                delayed_auto_start: s.delayed_auto_start,
                was_running: s.was_running,
                timestamp: now.clone(),
                profile_name: normalized.profile_name.clone(),
            })
        })
        .collect();
    state.merge_services(new_service_states);

    let mut existing_tasks = Vec::new();
    let mut missing_telemetry_targets = Vec::new();
    if normalized.enable_telemetry_tweak {
        for &group in TELEMETRY_TASK_GROUPS {
            let mut found_in_group = false;
            let mut had_query_error = false;
            for &task_path in group {
                match telemetry_mgr.query_task(task_path) {
                    Ok(task_state) => {
                        if task_state.existed {
                            found_in_group = true;
                            existing_tasks.push(task_state);
                        }
                    }
                    Err(err) => {
                        had_query_error = true;
                        let msg = format!(
                            "テレメトリタスク照会失敗 ({task_path}): {}",
                            err.user_message()
                        );
                        warnings.push(msg.clone());
                        let _ = logger.write(
                            LogLevel::Warn,
                            "telemetry task query failed",
                            json!({ "taskPath": task_path, "error": msg }),
                        );
                    }
                }
            }
            if !found_in_group && !had_query_error {
                if let Some(&primary_path) = group.first() {
                    missing_telemetry_targets.push(primary_path.to_string());
                }
            }
        }
        state.merge_telemetry_tasks(existing_tasks.clone());

        match telemetry_mgr.query_allow_telemetry() {
            Ok(reg_state) => state.set_telemetry_registry_if_absent(reg_state),
            Err(err) => {
                let msg = format!("AllowTelemetry レジストリ照会失敗: {}", err.user_message());
                warnings.push(msg.clone());
                let _ = logger.write(
                    LogLevel::Warn,
                    "telemetry registry query failed",
                    json!({ "error": msg }),
                );
            }
        }
    }

    StateStore::save(paths, &normalized.profile_name, &state)?;

    // 2. Apply service changes.
    let target_start = match normalized.service_startup_mode {
        StartupMode::Manual => SavedStartType::Manual,
        StartupMode::Disabled => SavedStartType::Disabled,
    };

    for item in &mut services {
        if item.status == ServiceRuntimeStatus::NotFound {
            continue;
        }
        let has_dependents = !item.dependent_services.is_empty();

        if item.status == ServiceRuntimeStatus::Running {
            if !has_dependents || normalized.aggressive {
                match service_mgr.stop_service(&item.service_name, normalized.aggressive) {
                    Ok(stopped_deps) => {
                        let _ = logger.write(
                            LogLevel::Info,
                            "service stopped",
                            json!({
                                "serviceName": item.service_name,
                                "stoppedDependents": stopped_deps,
                            }),
                        );
                    }
                    Err(err) => {
                        let msg = format!("{}: {}", item.service_name, err.user_message());
                        item.warning = format!("Stop failed: {}", err.user_message());
                        warnings.push(msg.clone());
                        let _ = logger.write(
                            LogLevel::Error,
                            "service stop failed",
                            json!({ "serviceName": item.service_name, "error": msg }),
                        );
                    }
                }
            } else {
                let _ = logger.write(
                    LogLevel::Warn,
                    "stop skipped due to dependents",
                    json!({
                        "serviceName": item.service_name,
                        "dependents": item.dependent_services,
                    }),
                );
            }
        }

        if item.start_type != Some(target_start) {
            match service_mgr.set_startup_type(&item.service_name, target_start, false) {
                Ok(()) => {
                    let _ = logger.write(
                        LogLevel::Info,
                        "startup type changed",
                        json!({
                            "serviceName": item.service_name,
                            "startType": normalized.service_startup_mode.as_str(),
                        }),
                    );
                }
                Err(err) => {
                    let msg = format!("{}: {}", item.service_name, err.user_message());
                    if item.warning.is_empty() {
                        item.warning = format!("Startup change failed: {}", err.user_message());
                    } else {
                        item.warning
                            .push_str(&format!("; Startup change failed: {}", err.user_message()));
                    }
                    warnings.push(msg.clone());
                    let _ = logger.write(
                        LogLevel::Error,
                        "service startup change failed",
                        json!({ "serviceName": item.service_name, "error": msg }),
                    );
                }
            }
        }
    }

    // 3. Apply optional telemetry tweaks.
    if normalized.enable_telemetry_tweak {
        for missing_path in &missing_telemetry_targets {
            let msg = format!("テレメトリタスクが見つかりません: {missing_path}");
            warnings.push(msg.clone());
            let _ = logger.write(
                LogLevel::Warn,
                "telemetry task not found",
                json!({ "taskPath": missing_path }),
            );
        }
        for task in &existing_tasks {
            if !task.existed {
                continue;
            }
            match telemetry_mgr.set_task_enabled(&task.task_path, false) {
                Ok(()) => {
                    let _ = logger.write(
                        LogLevel::Info,
                        "telemetry task disabled",
                        json!({ "taskPath": task.task_path }),
                    );
                }
                Err(err) => {
                    let msg = format!(
                        "タスク無効化失敗 ({}): {}",
                        task.task_path,
                        err.user_message()
                    );
                    warnings.push(msg.clone());
                    let _ = logger.write(
                        LogLevel::Error,
                        "telemetry task disable failed",
                        json!({ "taskPath": task.task_path, "error": msg }),
                    );
                }
            }
        }

        match telemetry_mgr.set_allow_telemetry_zero() {
            Ok(()) => {
                let _ = logger.write(
                    LogLevel::Info,
                    "telemetry tweak applied",
                    json!({ "profileName": normalized.profile_name }),
                );
            }
            Err(err) => {
                let msg = format!("AllowTelemetry 設定失敗: {}", err.user_message());
                warnings.push(msg.clone());
                let _ = logger.write(
                    LogLevel::Error,
                    "telemetry registry tweak failed",
                    json!({ "error": msg }),
                );
            }
        }
    }

    // 4. Memory cleanup.
    let memory = run_memory_cleanup_with_policy(
        normalized.purge_standby,
        settle_policy,
        memory_reader,
        memory_cleaner,
        logger,
    )?;
    warnings.extend(memory.warnings.iter().cloned());

    let summary = format!("Apply completed: {change_candidates} change candidates");
    let _ = logger.write(
        LogLevel::Info,
        "Apply completed",
        json!({
            "profileName": normalized.profile_name,
            "changeCandidates": change_candidates,
            "warningsCount": warnings.len(),
        }),
    );

    Ok(ControllerResult {
        ok: true,
        error: String::new(),
        mode: OperationMode::Apply,
        profile_name: normalized.profile_name,
        timestamp: now_rfc3339(),
        admin: true,
        services,
        warnings,
        memory: Some(memory),
        summary,
        message: "Optimization applied.".to_string(),
    })
}

/// Restores all services and telemetry settings recorded in saved state, deleting restored items.
pub fn run_restore(
    config: &Config,
    paths: &AppPaths,
    service_mgr: &dyn ServiceManager,
    telemetry_mgr: &dyn TelemetryManager,
    memory_reader: &dyn MemoryReader,
    privilege_probe: &dyn PrivilegeProbe,
    logger: &Logger,
) -> Result<ControllerResult> {
    let normalized = config.clone().normalize();
    let admin = privilege_probe.is_elevated()?;

    if !admin {
        let msg = "管理者権限が必要です。".to_string();
        let _ = logger.write(
            LogLevel::Error,
            "Restore rejected",
            json!({ "reason": "not admin", "profileName": normalized.profile_name }),
        );
        return Ok(rejected_result(
            OperationMode::Restore,
            &normalized.profile_name,
            false,
            Vec::new(),
            Vec::new(),
            msg,
        ));
    }

    let mut state = StateStore::load(paths, &normalized.profile_name)?;
    let mut restored_services = Vec::new();
    let mut warnings = Vec::new();

    for saved in state.services.clone() {
        if !is_allowed_service(&saved.service_name) {
            let msg = format!(
                "許可リスト外の保存サービス ({}) の復元をスキップしました。",
                saved.service_name
            );
            warnings.push(msg.clone());
            let _ = logger.write(
                LogLevel::Error,
                "restore skipped disallowed service",
                json!({ "serviceName": saved.service_name }),
            );
            continue;
        }

        let mut snapshot =
            match service_mgr.query_service(&saved.service_name, &normalized.profile_name) {
                Ok(s) => s,
                Err(err) => {
                    let msg = format!("{}: {}", saved.service_name, err.user_message());
                    warnings.push(msg.clone());
                    let _ = logger.write(
                        LogLevel::Error,
                        "restore query failed",
                        json!({ "serviceName": saved.service_name, "error": msg }),
                    );
                    continue;
                }
            };

        if snapshot.status == ServiceRuntimeStatus::NotFound {
            let msg = format!(
                "{}: 復元対象サービスが見つかりませんでした。",
                saved.service_name
            );
            snapshot.warning = msg.clone();
            warnings.push(msg);
            restored_services.push(snapshot);
            continue;
        }

        let mut step_failed = false;
        if let Err(err) = service_mgr.set_startup_type(
            &saved.service_name,
            saved.start_type,
            saved.delayed_auto_start,
        ) {
            let msg = format!("{}: {}", saved.service_name, err.user_message());
            snapshot.warning = format!("Restore startup failed: {}", err.user_message());
            warnings.push(msg.clone());
            let _ = logger.write(
                LogLevel::Error,
                "restore startup failed",
                json!({ "serviceName": saved.service_name, "error": msg }),
            );
            step_failed = true;
        }

        if !step_failed && saved.was_running && snapshot.status != ServiceRuntimeStatus::Running {
            if let Err(err) = service_mgr.start_service(&saved.service_name) {
                let msg = format!("{}: {}", saved.service_name, err.user_message());
                snapshot.warning = format!("Restore start failed: {}", err.user_message());
                warnings.push(msg.clone());
                let _ = logger.write(
                    LogLevel::Error,
                    "restore start failed",
                    json!({ "serviceName": saved.service_name, "error": msg }),
                );
                step_failed = true;
            }
        }

        if !step_failed {
            snapshot.planned_action = format!("Restored to {:?}", saved.start_type);
            state.remove_restored_service(&saved.service_name);
            let _ = logger.write(
                LogLevel::Info,
                "service restored",
                json!({
                    "serviceName": saved.service_name,
                    "startType": format!("{:?}", saved.start_type),
                    "wasRunning": saved.was_running,
                }),
            );
        }

        restored_services.push(snapshot);
    }

    for saved_task in state.telemetry_tasks.clone() {
        if !saved_task.existed {
            state.remove_restored_task(&saved_task.task_path);
            continue;
        }
        match telemetry_mgr.set_task_enabled(&saved_task.task_path, saved_task.was_enabled) {
            Ok(()) => {
                state.remove_restored_task(&saved_task.task_path);
                let _ = logger.write(
                    LogLevel::Info,
                    "telemetry task restored",
                    json!({
                        "taskPath": saved_task.task_path,
                        "wasEnabled": saved_task.was_enabled,
                    }),
                );
            }
            Err(err) => {
                let msg = format!(
                    "テレメトリタスク復元失敗 ({}): {}",
                    saved_task.task_path,
                    err.user_message()
                );
                warnings.push(msg.clone());
                let _ = logger.write(
                    LogLevel::Error,
                    "telemetry task restore failed",
                    json!({ "taskPath": saved_task.task_path, "error": msg }),
                );
            }
        }
    }

    if let Some(saved_reg) = state.telemetry_registry.clone() {
        match telemetry_mgr.restore_allow_telemetry(&saved_reg) {
            Ok(()) => {
                state.clear_restored_registry();
                let _ = logger.write(
                    LogLevel::Info,
                    "telemetry registry restored",
                    json!({
                        "existed": saved_reg.existed,
                        "previousDword": saved_reg.previous_dword,
                    }),
                );
            }
            Err(err) => {
                let msg = format!("AllowTelemetry 復元失敗: {}", err.user_message());
                warnings.push(msg.clone());
                let _ = logger.write(
                    LogLevel::Error,
                    "telemetry registry restore failed",
                    json!({ "error": msg }),
                );
            }
        }
    }

    StateStore::save(paths, &normalized.profile_name, &state)?;

    let memory_snapshot = memory_reader.snapshot()?;
    let memory = Some(MemoryOperationResult {
        before: None,
        after: memory_snapshot,
        freed_mb: 0.0,
        working_set: None,
        standby_list: None,
        warnings: Vec::new(),
    });

    let summary = format!(
        "Restore completed: {} services evaluated, remaining saved items={}",
        restored_services.len(),
        state.services.len()
            + state.telemetry_tasks.len()
            + usize::from(state.telemetry_registry.is_some())
    );
    let _ = logger.write(
        LogLevel::Info,
        "Restore completed",
        json!({
            "profileName": normalized.profile_name,
            "servicesCount": restored_services.len(),
            "warningsCount": warnings.len(),
            "stateEmpty": state.is_empty(),
        }),
    );

    Ok(ControllerResult {
        ok: true,
        error: String::new(),
        mode: OperationMode::Restore,
        profile_name: normalized.profile_name,
        timestamp: now_rfc3339(),
        admin: true,
        services: restored_services,
        warnings,
        memory,
        summary,
        message: "Restored from saved state.".to_string(),
    })
}

fn evaluate_targets(
    config: &Config,
    service_mgr: &dyn ServiceManager,
    logger: &Logger,
) -> (Vec<ServiceSnapshot>, Vec<String>, usize) {
    let targets = select_target_services(config);
    let mut services = Vec::with_capacity(targets.len());
    let mut warnings = Vec::new();
    let mut change_candidates = 0usize;

    for name in targets {
        match service_mgr.query_service(name, &config.profile_name) {
            Ok(mut snapshot) => {
                evaluate_planned_action(
                    &mut snapshot,
                    config.service_startup_mode,
                    config.aggressive,
                );
                if is_change_candidate(&snapshot, config.service_startup_mode, config.aggressive) {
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

    (services, warnings, change_candidates)
}

fn rejected_result(
    mode: OperationMode,
    profile_name: &str,
    admin: bool,
    services: Vec<ServiceSnapshot>,
    warnings: Vec<String>,
    error: String,
) -> ControllerResult {
    ControllerResult {
        ok: false,
        error,
        mode,
        profile_name: profile_name.to_string(),
        timestamp: now_rfc3339(),
        admin,
        services,
        warnings,
        memory: None,
        summary: format!("{} rejected.", mode.as_str()),
        message: String::new(),
    }
}
