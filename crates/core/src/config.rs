use std::fs;
use std::path::Path;

use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{AppError, Result};
use crate::paths::{write_atomic, AppPaths};

pub const DEFAULT_PROFILE_NAME: &str = "default";
const MAX_PROFILE_NAME_LEN: usize = 64;

/// Target startup mode applied to selected services.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, Default)]
pub enum StartupMode {
    #[default]
    Manual,
    Disabled,
}

impl StartupMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::Disabled => "Disabled",
        }
    }
}

impl<'de> Deserialize<'de> for StartupMode {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = Option::<String>::deserialize(deserializer)?;
        Ok(match raw.as_deref() {
            Some(s) if s.eq_ignore_ascii_case("Disabled") => Self::Disabled,
            _ => Self::Manual,
        })
    }
}

fn default_profile_name() -> String {
    DEFAULT_PROFILE_NAME.to_string()
}

fn default_true() -> bool {
    true
}

/// User configuration persisted at `%ProgramData%\RamRelease\config.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    #[serde(default = "default_profile_name")]
    pub profile_name: String,

    #[serde(default)]
    pub service_startup_mode: StartupMode,

    #[serde(default)]
    pub aggressive: bool,

    #[serde(default)]
    pub include_print_spooler: bool,

    #[serde(default)]
    pub include_windows_time: bool,

    #[serde(default)]
    pub include_font_cache: bool,

    #[serde(default)]
    pub include_windows_update: bool,

    #[serde(default)]
    pub include_wecsvc: bool,

    #[serde(default)]
    pub include_diag_svc: bool,

    #[serde(default)]
    pub enable_telemetry_tweak: bool,

    #[serde(default = "default_true")]
    pub purge_standby: bool,

    #[serde(default)]
    pub autostart: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            profile_name: default_profile_name(),
            service_startup_mode: StartupMode::Manual,
            aggressive: false,
            include_print_spooler: false,
            include_windows_time: false,
            include_font_cache: false,
            include_windows_update: false,
            include_wecsvc: false,
            include_diag_svc: false,
            enable_telemetry_tweak: false,
            purge_standby: true,
            autostart: false,
        }
    }
}

impl Config {
    /// Clamps invalid or unsafe combinations to safe defaults:
    /// - `profile_name` is sanitized to `[a-zA-Z0-9_.-]` (max 64 chars, fallback `"default"`).
    /// - `Disabled` startup mode is only permitted when `aggressive` is `true`; otherwise clamped to `Manual`.
    pub fn normalize(mut self) -> Self {
        self.profile_name = sanitize_profile_name(&self.profile_name);
        if !self.aggressive && self.service_startup_mode == StartupMode::Disabled {
            self.service_startup_mode = StartupMode::Manual;
        }
        self
    }

    /// Loads config from `%ProgramData%\RamRelease\config.json` (or custom path), returning normalized defaults
    /// if the file does not exist or contains malformed JSON.
    pub fn load(paths: &AppPaths) -> Result<Self> {
        Self::load_from_path(&paths.config_path())
    }

    /// Loads config from a specific file path, safely falling back on missing/corrupted files.
    pub fn load_from_path(path: &Path) -> Result<Self> {
        let raw = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => {
                return Err(AppError::io(
                    format!("設定ファイルを読み込めませんでした: {}", path.display()),
                    err,
                ))
            }
        };

        let trimmed = raw.trim().trim_start_matches('\u{feff}');
        if trimmed.is_empty() {
            return Ok(Self::default());
        }

        let parsed: Self = match serde_json::from_str(trimmed) {
            Ok(cfg) => cfg,
            Err(_) => return Ok(Self::default()),
        };

        Ok(parsed.normalize())
    }

    /// Normalizes and atomically persists config to `%ProgramData%\RamRelease\config.json`.
    pub fn save(&self, paths: &AppPaths) -> Result<Self> {
        self.save_to_path(&paths.config_path())
    }

    /// Normalizes and atomically persists config to a specific file path.
    pub fn save_to_path(&self, path: &Path) -> Result<Self> {
        let normalized = self.clone().normalize();
        let mut json = serde_json::to_string_pretty(&normalized)
            .map_err(|e| AppError::json("設定のシリアライズに失敗しました", e))?;
        json.push('\n');
        write_atomic(path, json.as_bytes())?;
        Ok(normalized)
    }
}

/// Sanitizes a profile name so it is safe to embed in state file names.
pub fn sanitize_profile_name(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(MAX_PROFILE_NAME_LEN)
        .collect();

    if cleaned.is_empty() || cleaned.chars().all(|c| c == '.') {
        DEFAULT_PROFILE_NAME.to_string()
    } else {
        cleaned
    }
}
