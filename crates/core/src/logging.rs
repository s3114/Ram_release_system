use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use time::OffsetDateTime;

use crate::error::{AppError, Result};

/// Maximum number of recent log entries returned for UI display.
pub const MAX_UI_LOG_ENTRIES: usize = 2000;

/// Severity level for controller logs.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// Structured log entry persisted in `controller-YYYYMMDD.jsonl` and formatted to `.log`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LogEntry {
    #[serde(default)]
    pub timestamp: String,
    pub level: LogLevel,
    pub message: String,
    #[serde(default)]
    pub meta: Value,
}

impl LogEntry {
    /// Formats a single `.log` line matching the legacy controller log format.
    pub fn format_text_line(&self) -> String {
        let meta_json = serde_json::to_string(&self.meta).unwrap_or_else(|_| "{}".to_string());
        format!(
            "{} [{}] {} {}",
            self.timestamp,
            self.level.as_str(),
            self.message,
            meta_json
        )
    }
}

/// Appends daily `.log` and `.jsonl` files and reads recent log history.
#[derive(Debug, Clone)]
pub struct Logger {
    logs_dir: PathBuf,
}

impl Logger {
    pub fn new(logs_dir: impl Into<PathBuf>) -> Self {
        Self {
            logs_dir: logs_dir.into(),
        }
    }

    pub fn logs_dir(&self) -> &Path {
        &self.logs_dir
    }

    /// Writes a log entry to today's `controller-YYYYMMDD.log` and `controller-YYYYMMDD.jsonl`.
    pub fn write(
        &self,
        level: LogLevel,
        message: impl Into<String>,
        meta: Value,
    ) -> Result<LogEntry> {
        let now = now_local_or_utc();
        self.write_at(now, level, message, meta)
    }

    /// Writes a log entry using an explicit timestamp (useful for deterministic testing).
    pub fn write_at(
        &self,
        at: OffsetDateTime,
        level: LogLevel,
        message: impl Into<String>,
        meta: Value,
    ) -> Result<LogEntry> {
        fs::create_dir_all(&self.logs_dir).map_err(|e| {
            AppError::io(
                format!(
                    "ログディレクトリを作成できませんでした: {}",
                    self.logs_dir.display()
                ),
                e,
            )
        })?;

        let timestamp = format_rfc3339(at);
        let date_tag = format_date_tag(at);
        let entry = LogEntry {
            timestamp,
            level,
            message: message.into(),
            meta: if meta.is_null() {
                Value::Object(Default::default())
            } else {
                meta
            },
        };

        let log_path = self.logs_dir.join(format!("controller-{date_tag}.log"));
        let jsonl_path = self.logs_dir.join(format!("controller-{date_tag}.jsonl"));

        let text_line = entry.format_text_line();
        append_line(&log_path, &text_line)?;

        let json_line = serde_json::to_string(&entry)
            .map_err(|e| AppError::json("ログエントリのシリアライズに失敗しました", e))?;
        append_line(&jsonl_path, &json_line)?;

        Ok(entry)
    }

    /// Reads up to `limit` (capped at `MAX_UI_LOG_ENTRIES`) most recent log entries across
    /// `controller-YYYYMMDD.jsonl` files in chronological order.
    pub fn read_recent(&self, limit: usize) -> Result<Vec<LogEntry>> {
        let capped_limit = limit.min(MAX_UI_LOG_ENTRIES);
        if capped_limit == 0 || !self.logs_dir.exists() {
            return Ok(Vec::new());
        }

        let mut files = Vec::new();
        let entries = fs::read_dir(&self.logs_dir).map_err(|e| {
            AppError::io(
                format!(
                    "ログディレクトリを読み取れませんでした: {}",
                    self.logs_dir.display()
                ),
                e,
            )
        })?;

        for entry_res in entries {
            let entry = entry_res.map_err(|e| AppError::io("ログ一覧の取得に失敗しました", e))?;
            let path = entry.path();
            if path.is_file() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if is_controller_jsonl(name) {
                        files.push(path);
                    }
                }
            }
        }

        files.sort();

        // Collect entries from newest files backwards until we have enough, then restore chronological order.
        let mut collected_reversed: Vec<LogEntry> = Vec::new();
        for path in files.iter().rev() {
            let file_entries = read_jsonl_file(path)?;
            for item in file_entries.into_iter().rev() {
                collected_reversed.push(item);
                if collected_reversed.len() >= capped_limit {
                    break;
                }
            }
            if collected_reversed.len() >= capped_limit {
                break;
            }
        }

        collected_reversed.reverse();
        Ok(collected_reversed)
    }
}

fn append_line(path: &Path, line: &str) -> Result<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| {
            AppError::io(
                format!("ログファイルを開けませんでした: {}", path.display()),
                e,
            )
        })?;

    writeln!(file, "{line}")
        .map_err(|e| AppError::io(format!("ログへ書き込めませんでした: {}", path.display()), e))?;
    Ok(())
}

fn read_jsonl_file(path: &Path) -> Result<Vec<LogEntry>> {
    let file = fs::File::open(path).map_err(|e| {
        AppError::io(
            format!("ログファイルを開けませんでした: {}", path.display()),
            e,
        )
    })?;
    let reader = BufReader::new(file);
    let mut out = Vec::new();

    for line_res in reader.lines() {
        let line = line_res.map_err(|e| {
            AppError::io(
                format!("ログ行の読み取りに失敗しました: {}", path.display()),
                e,
            )
        })?;
        let trimmed = line.trim().trim_start_matches('\u{feff}');
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<LogEntry>(trimmed) {
            out.push(parsed);
        }
    }

    Ok(out)
}

fn is_controller_jsonl(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if !lower.starts_with("controller-") || !lower.ends_with(".jsonl") {
        return false;
    }
    let digits = &lower["controller-".len()..lower.len() - ".jsonl".len()];
    digits.len() == 8 && digits.bytes().all(|b| b.is_ascii_digit())
}

pub fn now_local_or_utc() -> OffsetDateTime {
    OffsetDateTime::now_local().unwrap_or_else(|_| OffsetDateTime::now_utc())
}

pub fn now_rfc3339() -> String {
    format_rfc3339(now_local_or_utc())
}

fn format_rfc3339(dt: OffsetDateTime) -> String {
    dt.format(&Rfc3339)
        .unwrap_or_else(|_| dt.unix_timestamp().to_string())
}

fn format_date_tag(dt: OffsetDateTime) -> String {
    let fmt = format_description!("[year][month][day]");
    dt.format(&fmt).unwrap_or_else(|_| "19700101".to_string())
}
