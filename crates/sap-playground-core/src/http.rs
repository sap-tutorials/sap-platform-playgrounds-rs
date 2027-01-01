//! Virtual HTTP & Mesh Bus contracts allowing AppRouter, CAP, Python, and ABAP Cloud
//! WASM runtimes to communicate cleanly in-memory without raw sockets.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeKind {
    Abap,
    Cap,
    Python,
    Platform,
    Mesh,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualHttpRequest {
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub query: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
}

impl VirtualHttpRequest {
    pub fn get(path: impl Into<String>) -> Self {
        Self {
            method: "GET".to_owned(),
            path: path.into(),
            headers: BTreeMap::new(),
            query: BTreeMap::new(),
            body: None,
            user: None,
            roles: Vec::new(),
            scopes: Vec::new(),
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let lower = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| k.to_ascii_lowercase() == lower)
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualHttpResponse {
    pub status: u16,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json: Option<serde_json::Value>,
}

impl VirtualHttpResponse {
    pub fn json_ok(value: serde_json::Value) -> Self {
        Self::json(200, value)
    }

    pub fn json(status: u16, value: serde_json::Value) -> Self {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_owned(), "application/json".to_owned());
        let body = serde_json::to_string_pretty(&value).unwrap_or_else(|_| "{}".to_owned());
        Self {
            status,
            headers,
            body,
            json: Some(value),
        }
    }

    pub fn text(status: u16, content_type: &str, body: impl Into<String>) -> Self {
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_owned(), content_type.to_owned());
        Self {
            status,
            headers,
            body: body.into(),
            json: None,
        }
    }

    pub fn error(status: u16, code: &str, message: impl Into<String>) -> Self {
        Self::json(
            status,
            serde_json::json!({
                "error": {
                    "code": code,
                    "message": message.into()
                }
            }),
        )
    }
}

/// One traced hop inside the Virtual SAP Business AI Platform Mesh.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeshHop {
    pub seq: usize,
    pub component: String,
    pub runtime: String,
    pub action: String,
    pub target: String,
    pub status: u16,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeshTrace {
    pub hops: Vec<MeshHop>,
}

impl MeshTrace {
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &mut self,
        component: impl Into<String>,
        runtime: impl Into<String>,
        action: impl Into<String>,
        target: impl Into<String>,
        status: u16,
        detail: impl Into<String>,
        metadata: Option<serde_json::Value>,
    ) {
        let seq = self.hops.len() + 1;
        self.hops.push(MeshHop {
            seq,
            component: component.into(),
            runtime: runtime.into(),
            action: action.into(),
            target: target.into(),
            status,
            detail: detail.into(),
            metadata,
        });
    }
}

/// Trait implemented by virtual mesh destinations so CAP JS handlers and Python `requests`
/// can invoke downstream services (AppRouter, CAP, Python, ABAP Cloud OData V4) in-memory.
pub trait VirtualMeshHandler {
    fn dispatch(
        &mut self,
        destination_or_url: &str,
        req: VirtualHttpRequest,
    ) -> VirtualHttpResponse;
}
