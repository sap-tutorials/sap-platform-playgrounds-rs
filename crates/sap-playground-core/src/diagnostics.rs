//! Shared diagnostic, quick-fix, and console entry schemas.

use crate::limits::{MAX_CONSOLE_BYTES, MAX_CONSOLE_ENTRIES};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextEdit {
    pub file: String,
    pub start_line: usize,
    pub start_col: usize,
    pub end_line: usize,
    pub end_col: usize,
    pub replacement: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickFix {
    pub title: String,
    pub edits: Vec<TextEdit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaygroundDiagnostic {
    pub code: String,
    pub severity: DiagnosticSeverity,
    pub message: String,
    pub file: String,
    pub line: usize,
    pub column: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_column: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick_fix: Option<QuickFix>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConsoleLevel {
    Info,
    Warn,
    Error,
    Debug,
    Table,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleEntry {
    pub level: ConsoleLevel,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

/// Bounded console buffer enforcing `MAX_CONSOLE_ENTRIES` and `MAX_CONSOLE_BYTES`.
#[derive(Debug, Clone, Default)]
pub struct ConsoleBuffer {
    entries: Vec<ConsoleEntry>,
    bytes: usize,
    truncated: bool,
}

impl ConsoleBuffer {
    pub fn push(&mut self, level: ConsoleLevel, text: impl Into<String>) {
        self.push_with_data(level, text, None);
    }

    pub fn push_with_data(
        &mut self,
        level: ConsoleLevel,
        text: impl Into<String>,
        data: Option<serde_json::Value>,
    ) {
        if self.truncated {
            return;
        }
        let text = text.into();
        if self.entries.len() >= MAX_CONSOLE_ENTRIES || self.bytes + text.len() > MAX_CONSOLE_BYTES
        {
            self.truncated = true;
            self.entries.push(ConsoleEntry {
                level: ConsoleLevel::Warn,
                text: "[console output truncated at sandbox limit]".to_owned(),
                data: None,
            });
            return;
        }
        self.bytes += text.len();
        self.entries.push(ConsoleEntry { level, text, data });
    }

    pub fn entries(&self) -> &[ConsoleEntry] {
        &self.entries
    }

    pub fn into_entries(self) -> Vec<ConsoleEntry> {
        self.entries
    }

    pub fn is_truncated(&self) -> bool {
        self.truncated
    }
}
