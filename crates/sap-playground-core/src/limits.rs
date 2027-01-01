//! Hard compile-time sandbox ceilings matching `abap-cloud-rs` governance rules.

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const DEFAULT_FUEL: u64 = 250_000;
pub const HARD_MAX_FUEL: u64 = 1_000_000;
pub const HARD_MAX_HEAP_OBJECTS: usize = 100_000;
pub const MAX_WORKSPACE_FILES: usize = 32;
pub const MAX_WORKSPACE_SOURCE_BYTES: usize = 512 * 1024; // 512 KiB
pub const MAX_DB_TABLE_ROWS: usize = 5_000;
pub const MAX_CONSOLE_ENTRIES: usize = 1_000;
pub const MAX_CONSOLE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFile {
    pub name: String,
    #[serde(default)]
    pub lang: Option<String>,
    pub content: String,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SandboxError {
    #[error("SANDBOX_LIMIT_FILES: workspace has {0} files (max {MAX_WORKSPACE_FILES})")]
    TooManyFiles(usize),
    #[error("SANDBOX_LIMIT_SIZE: workspace has {0} bytes (max {MAX_WORKSPACE_SOURCE_BYTES})")]
    SourceTooLarge(usize),
    #[error("SANDBOX_FUEL_LIMIT: execution halted after {0} instructions (max {1})")]
    FuelExhausted(u64, u64),
    #[error("SANDBOX_HEAP_LIMIT: heap allocation limit ({0}) exceeded")]
    HeapExhausted(usize),
    #[error("SANDBOX_DB_LIMIT: table '{0}' exceeded {MAX_DB_TABLE_ROWS} rows")]
    DbRowLimit(String),
}

pub fn validate_workspace(files: &[WorkspaceFile]) -> Result<(), SandboxError> {
    if files.len() > MAX_WORKSPACE_FILES {
        return Err(SandboxError::TooManyFiles(files.len()));
    }
    let total_bytes: usize = files.iter().map(|f| f.content.len()).sum();
    if total_bytes > MAX_WORKSPACE_SOURCE_BYTES {
        return Err(SandboxError::SourceTooLarge(total_bytes));
    }
    Ok(())
}

/// Deterministic instruction fuel meter for pure-Rust VMs.
#[derive(Debug, Clone)]
pub struct FuelMeter {
    used: u64,
    limit: u64,
}

impl FuelMeter {
    pub fn new(limit: u64) -> Self {
        Self {
            used: 0,
            limit: limit.clamp(1_000, HARD_MAX_FUEL),
        }
    }

    pub fn consume(&mut self, amount: u64) -> Result<(), SandboxError> {
        self.used = self.used.saturating_add(amount);
        if self.used > self.limit {
            return Err(SandboxError::FuelExhausted(self.used, self.limit));
        }
        Ok(())
    }

    pub fn used(&self) -> u64 {
        self.used
    }

    pub fn limit(&self) -> u64 {
        self.limit
    }
}
