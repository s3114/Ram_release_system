use crate::config::Config;
use crate::error::{AppError, Result};

/// Maximum number of service modifications allowed in a single Apply operation.
pub const MAX_SERVICE_CHANGES: usize = 15;

/// Default target services always evaluated unless excluded by the forbidden list.
pub const SAFE_SERVICES: &[&str] = &["SysMain", "WSearch", "DiagTrack", "WerSvc"];

/// Optional services evaluated only when explicitly checked in the UI/config.
pub const OPTIONAL_SERVICES: &[&str] = &[
    "Spooler",
    "W32Time",
    "FontCache",
    "wuauserv",
    "Wecsvc",
    "DiagSvc",
];

/// Critical Windows services that must never be modified.
pub const FORBIDDEN_SERVICES: &[&str] = &[
    "RpcSs",
    "DcomLaunch",
    "BFE",
    "Dhcp",
    "WinDefend",
    "LanmanWorkstation",
    "NlaSvc",
    "LSM",
    "EventLog",
];

/// Returns `true` if the service name is in the forbidden list (case-insensitive).
pub fn is_forbidden_service(name: &str) -> bool {
    FORBIDDEN_SERVICES
        .iter()
        .any(|forbidden| forbidden.eq_ignore_ascii_case(name))
}

/// Returns `true` if the service name is in the allowlist and not forbidden (case-insensitive).
pub fn is_allowed_service(name: &str) -> bool {
    if is_forbidden_service(name) {
        return false;
    }
    SAFE_SERVICES
        .iter()
        .chain(OPTIONAL_SERVICES.iter())
        .any(|allowed| allowed.eq_ignore_ascii_case(name))
}

/// Selects target services based on `Config`, preserving deterministic order and never
/// auto-adding optional services (`wuauserv`, `Wecsvc`, `DiagSvc`, etc.) on `aggressive`.
pub fn select_target_services(config: &Config) -> Vec<&'static str> {
    let mut selected = Vec::with_capacity(SAFE_SERVICES.len() + OPTIONAL_SERVICES.len());

    let push_if_allowed = |list: &mut Vec<&'static str>, candidate: &'static str| {
        if !is_forbidden_service(candidate)
            && !list
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(candidate))
        {
            list.push(candidate);
        }
    };

    for &service in SAFE_SERVICES {
        push_if_allowed(&mut selected, service);
    }

    let optional_flags = [
        (config.include_print_spooler, "Spooler"),
        (config.include_windows_time, "W32Time"),
        (config.include_font_cache, "FontCache"),
        (config.include_windows_update, "wuauserv"),
        (config.include_wecsvc, "Wecsvc"),
        (config.include_diag_svc, "DiagSvc"),
    ];

    for (enabled, service) in optional_flags {
        if enabled {
            push_if_allowed(&mut selected, service);
        }
    }

    selected
}

/// Validates that the number of planned service modifications does not exceed `MAX_SERVICE_CHANGES`.
pub fn validate_change_count(candidate_count: usize) -> Result<()> {
    if candidate_count > MAX_SERVICE_CHANGES {
        return Err(AppError::Validation(format!(
            "変更対象サービス数 ({candidate_count}) が上限 ({MAX_SERVICE_CHANGES}) を超えています。"
        )));
    }
    Ok(())
}
