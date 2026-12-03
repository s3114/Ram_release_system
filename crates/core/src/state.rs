use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::sanitize_profile_name;
use crate::error::{AppError, Result};
use crate::paths::{write_atomic, AppPaths};

/// Original Windows service startup type recorded before Apply.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum SavedStartType {
    Automatic,
    Manual,
    Disabled,
}

/// Original state of a Windows service saved prior to modification.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SavedServiceState {
    pub service_name: String,
    pub status: String,
    pub start_type: SavedStartType,
    #[serde(default)]
    pub delayed_auto_start: bool,
    pub was_running: bool,
    pub timestamp: String,
    pub profile_name: String,
}

/// Original enabled state of a scheduled task saved prior to telemetry tweak.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SavedTaskState {
    pub task_path: String,
    pub was_enabled: bool,
    pub existed: bool,
    pub timestamp: String,
}

/// Original registry value (or absence) saved prior to telemetry tweak.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SavedRegistryValue {
    pub key_path: String,
    pub value_name: String,
    pub existed: bool,
    pub previous_dword: Option<u32>,
    pub timestamp: String,
}

/// Persistent pre-Apply snapshot used by Restore to revert services and telemetry settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct SavedState {
    #[serde(default)]
    pub profile_name: String,
    #[serde(default)]
    pub services: Vec<SavedServiceState>,
    #[serde(default)]
    pub telemetry_tasks: Vec<SavedTaskState>,
    #[serde(default)]
    pub telemetry_registry: Option<SavedRegistryValue>,
}

impl SavedState {
    pub fn new(profile_name: &str) -> Self {
        Self {
            profile_name: sanitize_profile_name(profile_name),
            services: Vec::new(),
            telemetry_tasks: Vec::new(),
            telemetry_registry: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.services.is_empty()
            && self.telemetry_tasks.is_empty()
            && self.telemetry_registry.is_none()
    }

    /// Merges newly captured service states without overwriting any already-saved entries.
    pub fn merge_services(&mut self, incoming: Vec<SavedServiceState>) {
        for item in incoming {
            let already_saved = self.services.iter().any(|existing| {
                existing
                    .service_name
                    .eq_ignore_ascii_case(&item.service_name)
            });
            if !already_saved {
                self.services.push(item);
            }
        }
    }

    /// Merges newly captured scheduled task states without overwriting already-saved entries.
    pub fn merge_telemetry_tasks(&mut self, incoming: Vec<SavedTaskState>) {
        for item in incoming {
            let already_saved = self
                .telemetry_tasks
                .iter()
                .any(|existing| existing.task_path.eq_ignore_ascii_case(&item.task_path));
            if !already_saved {
                self.telemetry_tasks.push(item);
            }
        }
    }

    /// Saves the original registry value only if no prior snapshot has been recorded yet.
    pub fn set_telemetry_registry_if_absent(&mut self, value: SavedRegistryValue) {
        if self.telemetry_registry.is_none() {
            self.telemetry_registry = Some(value);
        }
    }

    /// Removes a service from saved state after it has been successfully restored.
    pub fn remove_restored_service(&mut self, service_name: &str) {
        self.services
            .retain(|entry| !entry.service_name.eq_ignore_ascii_case(service_name));
    }

    /// Removes a scheduled task from saved state after it has been successfully restored.
    pub fn remove_restored_task(&mut self, task_path: &str) {
        self.telemetry_tasks
            .retain(|entry| !entry.task_path.eq_ignore_ascii_case(task_path));
    }

    /// Clears the saved registry entry after it has been successfully restored.
    pub fn clear_restored_registry(&mut self) {
        self.telemetry_registry = None;
    }
}

/// Reads and atomically persists `SavedState` files.
pub struct StateStore;

impl StateStore {
    /// Loads saved state for `profile_name`, returning an empty `SavedState` if no state file exists.
    pub fn load(paths: &AppPaths, profile_name: &str) -> Result<SavedState> {
        Self::load_from_path(&paths.state_path(profile_name), profile_name)
    }

    /// Loads saved state from a specific path.
    pub fn load_from_path(path: &Path, profile_name: &str) -> Result<SavedState> {
        let raw = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(SavedState::new(profile_name))
            }
            Err(err) => {
                return Err(AppError::io(
                    format!("状態ファイルを読み込めませんでした: {}", path.display()),
                    err,
                ))
            }
        };

        let trimmed = raw.trim().trim_start_matches('\u{feff}');
        if trimmed.is_empty() {
            return Ok(SavedState::new(profile_name));
        }

        let mut parsed: SavedState = serde_json::from_str(trimmed).map_err(|err| {
            AppError::json(
                format!("状態ファイルの解析に失敗しました: {}", path.display()),
                err,
            )
        })?;

        if parsed.profile_name.is_empty() {
            parsed.profile_name = sanitize_profile_name(profile_name);
        }

        Ok(parsed)
    }

    /// Saves state atomically, or removes the state file when all items have been restored.
    pub fn save(paths: &AppPaths, profile_name: &str, state: &SavedState) -> Result<()> {
        Self::save_to_path(&paths.state_path(profile_name), state)
    }

    /// Saves state atomically to a specific path, or removes the file if `state.is_empty()`.
    pub fn save_to_path(path: &Path, state: &SavedState) -> Result<()> {
        if state.is_empty() {
            match fs::remove_file(path) {
                Ok(()) => return Ok(()),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(err) => {
                    return Err(AppError::io(
                        format!("空の状態ファイルを削除できませんでした: {}", path.display()),
                        err,
                    ))
                }
            }
        }

        let mut json = serde_json::to_string_pretty(state)
            .map_err(|e| AppError::json("状態のシリアライズに失敗しました", e))?;
        json.push('\n');
        write_atomic(path, json.as_bytes())
    }
}
