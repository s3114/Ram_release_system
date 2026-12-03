use crate::error::{AppError, Result};
use crate::logging::now_rfc3339;
use crate::state::{SavedRegistryValue, SavedTaskState};

/// Scheduled tasks disabled by the optional telemetry tweak.
pub const TELEMETRY_TASKS: &[&str] = &[
    r"\Microsoft\Windows\Application Experience\Microsoft Compatibility Appraiser",
    r"\Microsoft\Windows\Customer Experience Improvement Program\Consolidator",
    r"\Microsoft\Windows\Application Experience\Microsoft Compatibility Appraiser Exp",
];

/// Logical telemetry targets grouped by OS-version variants.
/// On Windows 11 24H2+, Microsoft Compatibility Appraiser was renamed to `... Exp`.
pub const TELEMETRY_TASK_GROUPS: &[&[&str]] = &[
    &[
        r"\Microsoft\Windows\Application Experience\Microsoft Compatibility Appraiser",
        r"\Microsoft\Windows\Application Experience\Microsoft Compatibility Appraiser Exp",
    ],
    &[r"\Microsoft\Windows\Customer Experience Improvement Program\Consolidator"],
];

/// Registry key path and value name for Windows telemetry policy.
pub const TELEMETRY_REG_KEY_DISPLAY: &str =
    r"HKLM\SOFTWARE\Policies\Microsoft\Windows\DataCollection";
pub const TELEMETRY_REG_SUBKEY: &str = r"SOFTWARE\Policies\Microsoft\Windows\DataCollection";
pub const TELEMETRY_REG_VALUE_NAME: &str = "AllowTelemetry";

/// Abstraction over scheduled task and registry operations for telemetry suppression and restoration.
pub trait TelemetryManager {
    fn query_task(&self, task_path: &str) -> Result<SavedTaskState>;
    fn set_task_enabled(&self, task_path: &str, enabled: bool) -> Result<()>;
    fn query_allow_telemetry(&self) -> Result<SavedRegistryValue>;
    fn set_allow_telemetry_zero(&self) -> Result<()>;
    fn restore_allow_telemetry(&self, saved: &SavedRegistryValue) -> Result<()>;
}

/// Validates that `task_path` belongs to the fixed telemetry task allowlist.
pub fn ensure_allowed_telemetry_task(task_path: &str) -> Result<()> {
    if TELEMETRY_TASKS
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(task_path))
    {
        Ok(())
    } else {
        Err(AppError::Validation(format!(
            "許可リスト外のスケジュールタスクは操作できません: {task_path}"
        )))
    }
}

/// Splits a full task path like `\Microsoft\Windows\Foo\Bar` into (`\Microsoft\Windows\Foo`, `Bar`).
pub fn split_task_path(task_path: &str) -> Result<(&str, &str)> {
    let trimmed = task_path.trim();
    if let Some(pos) = trimmed.rfind('\\') {
        let folder = if pos == 0 { "\\" } else { &trimmed[..pos] };
        let name = &trimmed[pos + 1..];
        if !name.is_empty() {
            return Ok((folder, name));
        }
    }
    Err(AppError::Validation(format!(
        "不正なタスクパスです: {task_path}"
    )))
}

/// Helper to build a `SavedRegistryValue` snapshot.
pub fn make_saved_registry_value(existed: bool, previous_dword: Option<u32>) -> SavedRegistryValue {
    SavedRegistryValue {
        key_path: TELEMETRY_REG_KEY_DISPLAY.to_string(),
        value_name: TELEMETRY_REG_VALUE_NAME.to_string(),
        existed,
        previous_dword,
        timestamp: now_rfc3339(),
    }
}
