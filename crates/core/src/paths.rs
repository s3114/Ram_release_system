use std::fs;
use std::path::{Path, PathBuf};

use crate::config::sanitize_profile_name;
use crate::error::{AppError, Result};

/// Resolves application data paths under `%ProgramData%\RamRelease` (or a custom directory in tests).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    base_dir: PathBuf,
}

impl AppPaths {
    /// Creates paths rooted at a specific base directory.
    pub fn new(base_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
        }
    }

    /// Resolves `%ProgramData%\RamRelease`, falling back to `C:\ProgramData\RamRelease` if unset.
    pub fn from_program_data() -> Self {
        let program_data = std::env::var_os("ProgramData")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        Self::new(program_data.join("RamRelease"))
    }

    /// Base directory (`%ProgramData%\RamRelease`).
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    /// Path to `config.json`.
    pub fn config_path(&self) -> PathBuf {
        self.base_dir.join("config.json")
    }

    /// Directory containing controller log files.
    pub fn logs_dir(&self) -> PathBuf {
        self.base_dir.join("logs")
    }

    /// Path to the saved state file for the given profile name.
    pub fn state_path(&self, profile_name: &str) -> PathBuf {
        let safe = sanitize_profile_name(profile_name);
        self.base_dir.join(format!("state-{safe}.json"))
    }

    /// Path to the latest helper operation result (`%ProgramData%\RamRelease\last-result.json`).
    pub fn last_result_path(&self) -> PathBuf {
        self.base_dir.join("last-result.json")
    }

    /// Path to the user-scoped pending config staging file (`%LOCALAPPDATA%\RamRelease\pending-config.json`).
    pub fn default_pending_config_path() -> Result<PathBuf> {
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| {
                AppError::State("環境変数 LOCALAPPDATA が設定されていません。".to_string())
            })?;
        Ok(local_app_data
            .join("RamRelease")
            .join("pending-config.json"))
    }

    /// Ensures the base and logs directories exist.
    pub fn ensure_dirs(&self) -> Result<()> {
        fs::create_dir_all(&self.base_dir).map_err(|e| {
            AppError::io(
                format!(
                    "ディレクトリを作成できませんでした: {}",
                    self.base_dir.display()
                ),
                e,
            )
        })?;
        let logs = self.logs_dir();
        fs::create_dir_all(&logs).map_err(|e| {
            AppError::io(
                format!("ログディレクトリを作成できませんでした: {}", logs.display()),
                e,
            )
        })?;
        Ok(())
    }
}

/// Writes bytes to a temporary sibling file and atomically renames it into place.
pub(crate) fn write_atomic(target: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            AppError::io(
                format!("親ディレクトリを作成できませんでした: {}", parent.display()),
                e,
            )
        })?;
    }

    let pid = std::process::id();
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("data");
    let tmp_path = target.with_file_name(format!("{file_name}.{pid}.tmp"));

    fs::write(&tmp_path, content).map_err(|e| {
        AppError::io(
            format!("一時ファイルへ書き込めませんでした: {}", tmp_path.display()),
            e,
        )
    })?;

    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(AppError::io(
            format!("ファイルを置換できませんでした: {}", target.display()),
            err,
        ));
    }

    Ok(())
}
