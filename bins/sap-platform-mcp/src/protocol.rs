//! Stateless Streamable HTTP and stdio Model Context Protocol (MCP) JSON-RPC 2.0
//! envelope, negotiation, and response formatting for the **MCP server for SAP platform**.

use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::tools::{dispatch_tool, list_tools};

pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-03-26", "2024-11-05"];
pub const SERVER_NAME: &str = "sap-platform-mcp";
pub const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Negotiate the Model Context Protocol (MCP) version requested during `initialize`.
#[must_use]
pub fn negotiate_protocol_version(requested: Option<&str>) -> &'static str {
    if let Some(req) = requested.map(str::trim).filter(|s| !s.is_empty())
        && let Some(&matched) = SUPPORTED_PROTOCOL_VERSIONS.iter().find(|&&v| v == req)
    {
        return matched;
    }
    MCP_PROTOCOL_VERSION
}

/// Inbound JSON-RPC 2.0 request envelope.
#[derive(Debug, Clone, Deserialize)]
pub struct JsonRpcRequest {
    #[serde(default)]
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// Outbound JSON-RPC 2.0 response envelope.
#[derive(Debug, Clone, Serialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    #[must_use]
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    #[must_use]
    pub fn err(id: Value, code: i32, message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data,
            }),
        }
    }
}

/// Model Context Protocol tool definition returned by `tools/list`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

impl ToolDefinition {
    #[must_use]
    pub fn new(name: &'static str, description: &'static str, input_schema: Value) -> Self {
        Self {
            name,
            description,
            input_schema,
            output_schema: None,
        }
    }
}

/// Wrap a structured JSON tool result into the standard MCP `tools/call` response shape.
#[must_use]
pub fn tool_result_json(payload: &Value) -> Value {
    let text = serde_json::to_string_pretty(payload).unwrap_or_else(|_| "{}".to_owned());
    json!({
        "content": [{ "type": "text", "text": text }],
        "structuredContent": payload,
        "isError": false,
    })
}

/// Wrap an application-level tool error into MCP `tools/call` with `isError: true`.
#[must_use]
pub fn tool_error(message: impl Into<String>) -> Value {
    let msg = message.into();
    json!({
        "content": [{ "type": "text", "text": msg }],
        "structuredContent": {
            "ok": false,
            "error": msg,
        },
        "isError": true,
    })
}

/// Return true if caller explicitly requested SSE stream framing without `application/json`.
#[must_use]
pub fn prefers_sse(headers: &HeaderMap) -> bool {
    let Some(accept) = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let lower = accept.to_ascii_lowercase();
    lower.contains("text/event-stream") && !lower.contains("application/json")
}

/// Serialize a JSON-RPC response either as `application/json` or Streamable HTTP SSE.
#[must_use]
pub fn render_rpc_response(
    status: StatusCode,
    headers: &HeaderMap,
    payload: &JsonRpcResponse,
) -> Response {
    if prefers_sse(headers) {
        let data = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_owned());
        let body = format!("event: message\ndata: {data}\n\n");
        let mut resp = (status, body).into_response();
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
        resp.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        resp
    } else {
        (status, Json(payload)).into_response()
    }
}

/// Build the MCP `initialize` result for the **MCP server for SAP platform**.
#[must_use]
pub fn initialize_result_for_version(mode_label: &str, requested_version: Option<&str>) -> Value {
    let negotiated = negotiate_protocol_version(requested_version);
    json!({
        "protocolVersion": negotiated,
        "capabilities": {
            "tools": { "listChanged": false }
        },
        "serverInfo": {
            "name": SERVER_NAME,
            "title": "MCP server for SAP platform",
            "version": SERVER_VERSION,
            "mode": mode_label,
            "platform": "SAP Business AI Platform",
            "runtimes": ["cap", "python", "platform", "mesh"],
            "license": "SAP Developer License Agreement v3.2 (educational sandbox; non-production)"
        },
        "instructions": "Stateless pure-Rust Model Context Protocol (MCP) server for SAP platform providing deterministic, fuel-capped educational sandboxes for SAP Business AI Platform: SAP Cloud Application Programming Model (CAP) CDS/OData V4 + JS handlers, Python 3 with SAP HANA Cloud Vector Engine and SAP Generative AI Hub mock shims, Cloud Foundry runtime on SAP platform and Kyma runtime on SAP platform CLI & descriptor simulators, OAuth 2.0 service on SAP platform / Application Router debugging, and the Virtual SAP Business AI Platform Mesh."
    })
}

/// Core transport-agnostic JSON-RPC 2.0 MCP request dispatcher (shared by HTTP and `--stdio`).
#[must_use]
pub fn handle_rpc_request_sync(mode_label: &str, req: JsonRpcRequest) -> JsonRpcResponse {
    if !req.jsonrpc.is_empty() && req.jsonrpc != "2.0" {
        return JsonRpcResponse::err(
            req.id.unwrap_or(Value::Null),
            -32600,
            format!(
                "Invalid Request: unsupported jsonrpc version '{}'",
                req.jsonrpc
            ),
            None,
        );
    }

    let id = req.id.unwrap_or(Value::Null);

    match req.method.as_str() {
        "initialize" => {
            let requested = req.params.get("protocolVersion").and_then(Value::as_str);
            JsonRpcResponse::ok(id, initialize_result_for_version(mode_label, requested))
        }
        "ping" | "notifications/initialized" | "notifications/cancelled" => {
            JsonRpcResponse::ok(id, json!({}))
        }
        "tools/list" => {
            let tools = list_tools();
            JsonRpcResponse::ok(id, json!({ "tools": tools }))
        }
        "tools/call" => {
            let tool_name = req.params.get("name").and_then(Value::as_str).unwrap_or("");
            if tool_name.is_empty() {
                JsonRpcResponse::err(id, -32602, "tools/call requires params.name", None)
            } else {
                let tool_args = req
                    .params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let outcome = dispatch_tool(tool_name, &tool_args);
                JsonRpcResponse::ok(id, outcome)
            }
        }
        other => JsonRpcResponse::err(id, -32601, format!("Method not found: {other}"), None),
    }
}
