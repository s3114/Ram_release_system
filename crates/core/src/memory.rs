use serde::{Deserialize, Serialize};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use crate::error::{AppError, Result};

/// Physical memory statistics snapshot in megabytes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MemorySnapshot {
    pub total_mb: f64,
    pub free_mb: f64,
    pub used_mb: f64,
    pub used_percent: f64,
}

impl MemorySnapshot {
    /// Builds a snapshot from total and available physical memory in bytes, rounded to 0.1 MB.
    pub fn from_bytes(total_bytes: u64, avail_bytes: u64) -> Self {
        const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
        let total_mb_raw = total_bytes as f64 / BYTES_PER_MIB;
        let free_mb_raw = avail_bytes as f64 / BYTES_PER_MIB;
        let used_mb_raw = (total_mb_raw - free_mb_raw).max(0.0);
        let used_percent_raw = if total_mb_raw > 0.0 {
            (used_mb_raw / total_mb_raw) * 100.0
        } else {
            0.0
        };

        Self {
            total_mb: round1(total_mb_raw),
            free_mb: round1(free_mb_raw),
            used_mb: round1(used_mb_raw),
            used_percent: round1(used_percent_raw),
        }
    }
}

/// Memory evaluation/cleanup summary returned inside `ControllerResult`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MemoryOperationResult {
    pub before: Option<MemorySnapshot>,
    pub after: MemorySnapshot,
    pub freed_mb: f64,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Abstraction over physical memory inspection so controller logic is unit-testable.
pub trait MemoryReader {
    fn snapshot(&self) -> Result<MemorySnapshot>;
}

/// Live Windows memory reader backed by `GlobalMemoryStatusEx`.
#[derive(Debug, Default, Clone, Copy)]
pub struct Win32MemoryReader;

impl MemoryReader for Win32MemoryReader {
    fn snapshot(&self) -> Result<MemorySnapshot> {
        query_global_memory_status()
    }
}

fn query_global_memory_status() -> Result<MemorySnapshot> {
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };

    // SAFETY: `status` is stack-allocated with `dwLength` initialized to its exact byte size.
    unsafe {
        GlobalMemoryStatusEx(&mut status).map_err(|err| AppError::Win32 {
            operation: "GlobalMemoryStatusEx".to_string(),
            code: err.code().0 as u32,
            message: err.message(),
        })?;
    }

    Ok(MemorySnapshot::from_bytes(
        status.ullTotalPhys,
        status.ullAvailPhys,
    ))
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}
