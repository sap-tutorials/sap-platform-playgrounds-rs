//! Shared pure-Rust types, sandbox ceilings, virtual HTTP mesh contracts,
//! diagnostic/highlight schemas, and pre-seeded SAP educational datasets
//! for the SAP Business AI Platform multi-runtime WebAssembly playgrounds.

#![forbid(unsafe_code)]

pub mod diagnostics;
pub mod events;
pub mod highlight;
pub mod http;
pub mod limits;
pub mod notebook;
pub mod pii;
pub mod seed;

pub use diagnostics::{
    ConsoleEntry, ConsoleLevel, DiagnosticSeverity, PlaygroundDiagnostic, QuickFix, TextEdit,
};
pub use events::{CloudEvent, topic_matches};
pub use highlight::{HighlightSpan, highlight_generic_source};
pub use http::{
    MeshHop, MeshTrace, RuntimeKind, VirtualHttpRequest, VirtualHttpResponse, VirtualMeshHandler,
};
pub use limits::{
    DEFAULT_FUEL, FuelMeter, HARD_MAX_FUEL, HARD_MAX_HEAP_OBJECTS, MAX_CONSOLE_BYTES,
    MAX_CONSOLE_ENTRIES, MAX_DB_TABLE_ROWS, MAX_WORKSPACE_FILES, MAX_WORKSPACE_SOURCE_BYTES,
    SandboxError, WorkspaceFile, validate_workspace,
};
pub use notebook::{
    NotebookCellInput, NotebookCellKind, NotebookCellResult, NotebookChartOutput,
    NotebookChartSeries, NotebookTableOutput,
};
pub use pii::{MaskedEntity, PiiMaskingResult, evaluate_content_filter, mask_pii};
pub use seed::{
    SeedTable, bookshop_seed_tables, cosine_similarity, deterministic_embedding, dmo_seed_tables,
    hana_vector_seed_table, l2_distance,
};

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Shared caller context across CAP, Python, SAP Business AI Platform Simulator, and Mesh runs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeContext {
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub tenant: Option<String>,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub max_fuel: Option<u64>,
}

impl RuntimeContext {
    pub fn effective_user(&self) -> &str {
        self.user
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("developer@sap.example")
    }

    pub fn effective_fuel(&self) -> u64 {
        self.max_fuel
            .unwrap_or(DEFAULT_FUEL)
            .clamp(1_000, HARD_MAX_FUEL)
    }

    pub fn has_role(&self, role: &str) -> bool {
        let needle = role.trim().to_ascii_lowercase();
        if needle == "authenticated-user" {
            return self
                .user
                .as_deref()
                .is_some_and(|u| !u.trim().is_empty() && u != "anonymous")
                || !self.roles.is_empty()
                || !self.scopes.is_empty();
        }
        if needle == "any" {
            return true;
        }
        self.roles.iter().chain(self.scopes.iter()).any(|r| {
            let lower = r.to_ascii_lowercase();
            lower == needle || lower.ends_with(&format!(".{needle}"))
        })
    }
}
