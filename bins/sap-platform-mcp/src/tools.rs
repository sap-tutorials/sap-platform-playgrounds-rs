//! Model Context Protocol (MCP) tool registry and stateless dispatcher for the
//! **MCP server for SAP platform** (`cap_*`, `python_*`, and `platform_*`).

use std::collections::BTreeMap;

use sap_cap_playground::{compile_cap_workspace, run_cap_request};
use sap_platform_mesh::run_mesh_request;
use sap_platform_sim::{RouteEvalInput, parse_and_analyze_mta, run_platform_sim};
use sap_platform_wasm::get_starter_templates_json;
use sap_playground_core::{DiagnosticSeverity, RuntimeContext, VirtualHttpRequest, WorkspaceFile};
use sap_python_playground::{check_python_workspace, run_python_workspace};
use serde_json::{Value, json};

use crate::protocol::{ToolDefinition, tool_error, tool_result_json};

fn workspace_files_schema(required_desc: &str) -> Value {
    json!({
        "type": "array",
        "description": required_desc,
        "items": {
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "Relative workspace file path (e.g. db/schema.cds, srv/cat-service.js, main.py, mta.yaml, xs-app.json, xs-security.json)."
                },
                "content": {
                    "type": "string",
                    "description": "UTF-8 file source content."
                },
                "lang": {
                    "type": "string",
                    "description": "Optional language hint (cds, javascript, python, yaml, json, csv, abap)."
                }
            },
            "required": ["name", "content"]
        }
    })
}

fn runtime_context_schema() -> Value {
    json!({
        "type": "object",
        "description": "Optional caller RuntimeContext (user, roles, scopes, tenant, locale, date, env, maxFuel).",
        "properties": {
            "user": { "type": "string" },
            "roles": { "type": "array", "items": { "type": "string" } },
            "scopes": { "type": "array", "items": { "type": "string" } },
            "tenant": { "type": "string" },
            "locale": { "type": "string" },
            "date": { "type": "string", "description": "Optional ISO or YYYYMMDD date." },
            "env": { "type": "object", "additionalProperties": { "type": "string" } },
            "maxFuel": { "type": "integer", "minimum": 1000, "maximum": 1000000 }
        }
    })
}

/// Return all 10 Model Context Protocol tool definitions exposed by `sap-platform-mcp`.
#[must_use]
pub fn list_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition::new(
            "cap_compile_cds",
            "Compile a CAP CDS workspace into CSN JSON, SQLite DDL, SAP HANA Cloud DDL, and OData V4 EDMX $metadata along with CAP 10 clean-core diagnostics.",
            json!({
                "type": "object",
                "properties": {
                    "files": workspace_files_schema("CAP workspace files (*.cds, *.js, *.csv, package.json, .cdsrc.json).")
                },
                "required": ["files"]
            }),
        ),
        ToolDefinition::new(
            "cap_odata_request",
            "Execute an OData V4 request (GET/POST/PATCH/PUT/DELETE, $filter, $expand, $batch, actions, functions) against a CAP CDS and JavaScript workspace with RBAC user/role context.",
            json!({
                "type": "object",
                "properties": {
                    "files": workspace_files_schema("CAP workspace files (*.cds, *.js, *.csv, package.json)."),
                    "method": {
                        "type": "string",
                        "enum": ["GET", "POST", "PATCH", "PUT", "DELETE"],
                        "default": "GET",
                        "description": "HTTP method."
                    },
                    "path": {
                        "type": "string",
                        "description": "OData V4 request path (e.g. /odata/v4/catalog/Books?$top=5&$expand=author)."
                    },
                    "query": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "Optional OData query parameters ($filter, $orderby, $select, $top, $skip, $count, $expand, $search)."
                    },
                    "headers": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "Optional HTTP request headers."
                    },
                    "body": {
                        "description": "Optional request body (UTF-8 string or JSON object/array)."
                    },
                    "user": { "type": "string", "description": "Optional caller username." },
                    "roles": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional RBAC roles evaluated by @requires and @restrict."
                    },
                    "scopes": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional OAuth 2.0 scopes."
                    },
                    "maxFuel": {
                        "type": "integer",
                        "minimum": 1000,
                        "maximum": 1000000,
                        "description": "Optional VM instruction fuel ceiling."
                    },
                    "context": runtime_context_schema()
                },
                "required": ["files", "path"]
            }),
        ),
        ToolDefinition::new(
            "cap_check_workspace",
            "Run static CAP CDS syntax parsing, JavaScript handler syntax checks, and CAP 10 clean-core lint rules returning structured diagnostics and Quick Fixes.",
            json!({
                "type": "object",
                "properties": {
                    "files": workspace_files_schema("CAP workspace files (*.cds, *.js, package.json, .cdsrc.json).")
                },
                "required": ["files"]
            }),
        ),
        ToolDefinition::new(
            "python_run_workspace",
            "Execute Python 3 code in the fuel-capped pure-Rust sandbox with SAP Business AI Platform mock shims (hdbcli + SAP HANA Cloud Vector Engine, hana_ml, gen_ai_hub, ai_core_sdk, cfenv, sap.cf_logging).",
            json!({
                "type": "object",
                "properties": {
                    "files": workspace_files_schema("Python 3 workspace files (*.py). Omit if passing single-file `code` shorthand."),
                    "code": {
                        "type": "string",
                        "description": "Optional single-file Python 3 source shorthand (wrapped as main.py)."
                    },
                    "entryFile": {
                        "type": "string",
                        "description": "Optional entry Python filename (defaults to main.py, app.py, or first .py file)."
                    },
                    "vcapServices": {
                        "type": "object",
                        "description": "Optional VCAP_SERVICES JSON object exposed to cfenv.AppEnv()."
                    },
                    "user": { "type": "string" },
                    "roles": { "type": "array", "items": { "type": "string" } },
                    "scopes": { "type": "array", "items": { "type": "string" } },
                    "env": { "type": "object", "additionalProperties": { "type": "string" } },
                    "maxFuel": { "type": "integer", "minimum": 1000, "maximum": 1000000 },
                    "context": runtime_context_schema()
                }
            }),
        ),
        ToolDefinition::new(
            "python_check_workspace",
            "Parse and statically syntax-check Python 3 workspace files, returning structured line and column diagnostics.",
            json!({
                "type": "object",
                "properties": {
                    "files": workspace_files_schema("Python 3 workspace files (*.py). Omit if passing `code` shorthand."),
                    "code": {
                        "type": "string",
                        "description": "Optional single-file Python 3 source shorthand."
                    },
                    "fileName": {
                        "type": "string",
                        "default": "main.py",
                        "description": "Filename used when passing `code` shorthand."
                    }
                }
            }),
        ),
        ToolDefinition::new(
            "platform_sim_run_cli",
            "Execute btp, cf, and mbt CLI commands against the in-memory SAP Business AI Platform simulator (Cloud Foundry runtime on SAP platform and Kyma runtime on SAP platform) and return the updated topology, diagnostics, and live VCAP_SERVICES.",
            json!({
                "type": "object",
                "properties": {
                    "commands": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Ordered list of btp, cf, or mbt CLI commands to execute."
                    },
                    "command": {
                        "type": "string",
                        "description": "Optional single CLI command shorthand if `commands` is omitted."
                    },
                    "files": workspace_files_schema("Optional platform descriptor files (mta.yaml, xs-security.json, xs-app.json, destinations.json)."),
                    "user": { "type": "string" },
                    "roles": { "type": "array", "items": { "type": "string" } },
                    "scopes": { "type": "array", "items": { "type": "string" } },
                    "context": runtime_context_schema()
                }
            }),
        ),
        ToolDefinition::new(
            "platform_sim_eval_route",
            "Evaluate an Application Router (xs-app.json) route with a simulated OAuth 2.0 service on SAP platform / XSUAA (xs-security.json) persona JWT and trace 200/401/403/404 forwarding decisions.",
            json!({
                "type": "object",
                "properties": {
                    "files": workspace_files_schema("Workspace descriptor files containing xs-app.json and optionally xs-security.json and destinations.json."),
                    "method": {
                        "type": "string",
                        "enum": ["GET", "POST", "PATCH", "PUT", "DELETE", "HEAD", "OPTIONS"],
                        "default": "GET",
                        "description": "HTTP method."
                    },
                    "path": {
                        "type": "string",
                        "description": "Request path to match and rewrite against xs-app.json routes."
                    },
                    "persona": {
                        "type": "string",
                        "description": "Optional simulated OAuth 2.0 persona (e.g. anonymous, viewer, developer, admin, or custom role-template name)."
                    },
                    "user": { "type": "string" },
                    "roles": { "type": "array", "items": { "type": "string" } },
                    "scopes": { "type": "array", "items": { "type": "string" } },
                    "context": runtime_context_schema()
                },
                "required": ["files", "path"]
            }),
        ),
        ToolDefinition::new(
            "platform_sim_lint_mta",
            "Lint an mta.yaml descriptor, build its topological deployment dependency graph, and detect broken requires references, deprecated buildpacks, or circular dependencies.",
            json!({
                "type": "object",
                "properties": {
                    "files": workspace_files_schema("Workspace files containing mta.yaml or mta.yml. Omit if passing `mtaYaml` shorthand."),
                    "mtaYaml": {
                        "type": "string",
                        "description": "Optional inline mta.yaml content shorthand."
                    },
                    "fileName": {
                        "type": "string",
                        "default": "mta.yaml",
                        "description": "Filename used when passing `mtaYaml` shorthand."
                    }
                }
            }),
        ),
        ToolDefinition::new(
            "platform_mesh_request",
            "Run an end-to-end request across the Virtual SAP Business AI Platform Mesh (AppRouter -> OAuth 2.0 service on SAP platform / XSUAA -> Destination Service -> CAP / Python / ABAP Cloud) returning the HTTP response and hop-by-hop trace.",
            json!({
                "type": "object",
                "properties": {
                    "files": workspace_files_schema("Multi-runtime workspace files (xs-app.json, xs-security.json, destinations.json, mta.yaml, CAP *.cds/*.js, Python *.py, etc.)."),
                    "method": {
                        "type": "string",
                        "enum": ["GET", "POST", "PATCH", "PUT", "DELETE"],
                        "default": "GET",
                        "description": "Inbound HTTP method."
                    },
                    "path": {
                        "type": "string",
                        "description": "Inbound HTTP request path routed through the Virtual SAP Business AI Platform Mesh."
                    },
                    "query": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "Optional query parameters."
                    },
                    "headers": {
                        "type": "object",
                        "additionalProperties": { "type": "string" },
                        "description": "Optional HTTP headers."
                    },
                    "body": {
                        "description": "Optional request body (UTF-8 string or JSON object/array)."
                    },
                    "persona": {
                        "type": "string",
                        "description": "Optional simulated OAuth 2.0 persona (e.g. anonymous, viewer, developer, admin)."
                    },
                    "user": { "type": "string" },
                    "roles": { "type": "array", "items": { "type": "string" } },
                    "scopes": { "type": "array", "items": { "type": "string" } },
                    "maxFuel": { "type": "integer", "minimum": 1000, "maximum": 1000000 },
                    "context": runtime_context_schema()
                },
                "required": ["files", "path"]
            }),
        ),
        ToolDefinition::new(
            "platform_list_starters",
            "List curated starter workspaces for SAP CAP, Python with SAP HANA Cloud Vector Engine and SAP Generative AI Hub, SAP Business AI Platform Simulator, and Virtual SAP Business AI Platform Mesh.",
            json!({
                "type": "object",
                "properties": {
                    "runtime": {
                        "type": "string",
                        "enum": ["cap", "python", "platform", "mesh"],
                        "description": "Optional runtime filter."
                    },
                    "includeFiles": {
                        "type": "boolean",
                        "default": true,
                        "description": "When false, omits full file contents and returns starter metadata summaries only."
                    }
                }
            }),
        ),
    ]
}

/// Dispatch one Model Context Protocol `tools/call` invocation synchronously.
#[must_use]
pub fn dispatch_tool(name: &str, args: &Value) -> Value {
    match name {
        "cap_compile_cds" => handle_cap_compile_cds(args),
        "cap_odata_request" => handle_cap_odata_request(args),
        "cap_check_workspace" => handle_cap_check_workspace(args),
        "python_run_workspace" => handle_python_run_workspace(args),
        "python_check_workspace" => handle_python_check_workspace(args),
        "platform_sim_run_cli" => handle_platform_sim_run_cli(args),
        "platform_sim_eval_route" => handle_platform_sim_eval_route(args),
        "platform_sim_lint_mta" => handle_platform_sim_lint_mta(args),
        "platform_mesh_request" => handle_platform_mesh_request(args),
        "platform_list_starters" => handle_platform_list_starters(args),
        other => tool_error(format!(
            "Unknown tool '{other}' on MCP server for SAP platform"
        )),
    }
}

// ---------------------------------------------------------------------------
// Individual Tool Implementations
// ---------------------------------------------------------------------------

fn handle_cap_compile_cds(args: &Value) -> Value {
    let files = match parse_required_files(args) {
        Ok(f) => f,
        Err(msg) => return tool_error(msg),
    };
    let result = compile_cap_workspace(&files);
    match serde_json::to_value(&result) {
        Ok(val) => tool_result_json(&val),
        Err(err) => tool_error(format!("Failed to serialize CAP compile result: {err}")),
    }
}

fn handle_cap_odata_request(args: &Value) -> Value {
    let files = match parse_required_files(args) {
        Ok(f) => f,
        Err(msg) => return tool_error(msg),
    };
    let ctx = parse_runtime_context(args);
    let req = match parse_http_request(args, &ctx) {
        Ok(r) => r,
        Err(msg) => return tool_error(msg),
    };

    let result = run_cap_request(&files, req, &ctx, None);
    match serde_json::to_value(&result) {
        Ok(val) => tool_result_json(&val),
        Err(err) => tool_error(format!("Failed to serialize CAP OData result: {err}")),
    }
}

fn handle_cap_check_workspace(args: &Value) -> Value {
    let files = match parse_required_files(args) {
        Ok(f) => f,
        Err(msg) => return tool_error(msg),
    };
    let compiled = compile_cap_workspace(&files);
    let error_count = compiled
        .diagnostics
        .iter()
        .filter(|d| d.severity == DiagnosticSeverity::Error)
        .count();
    let warning_count = compiled
        .diagnostics
        .iter()
        .filter(|d| d.severity == DiagnosticSeverity::Warning)
        .count();
    let services: Vec<Value> = compiled
        .services
        .iter()
        .map(|s| {
            json!({
                "name": s.name,
                "path": s.path,
                "entitySets": s.entity_sets,
                "actions": s.actions,
                "functions": s.functions,
            })
        })
        .collect();

    tool_result_json(&json!({
        "ok": compiled.ok,
        "errorCount": error_count,
        "warningCount": warning_count,
        "diagnostics": compiled.diagnostics,
        "services": services,
    }))
}

fn handle_python_run_workspace(args: &Value) -> Value {
    let files = match parse_python_files(args) {
        Ok(f) => f,
        Err(msg) => return tool_error(msg),
    };
    let entry_file = args
        .get("entryFile")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let vcap_services = args.get("vcapServices").filter(|v| !v.is_null());
    let ctx = parse_runtime_context(args);

    let result = run_python_workspace(&files, entry_file, &ctx, vcap_services, None);
    match serde_json::to_value(&result) {
        Ok(val) => tool_result_json(&val),
        Err(err) => tool_error(format!("Failed to serialize Python run result: {err}")),
    }
}

fn handle_python_check_workspace(args: &Value) -> Value {
    let files = match parse_python_files(args) {
        Ok(f) => f,
        Err(msg) => return tool_error(msg),
    };
    let diagnostics = check_python_workspace(&files);
    let ok = !diagnostics
        .iter()
        .any(|d| d.severity == DiagnosticSeverity::Error);
    tool_result_json(&json!({
        "ok": ok,
        "diagnosticCount": diagnostics.len(),
        "diagnostics": diagnostics,
    }))
}

fn handle_platform_sim_run_cli(args: &Value) -> Value {
    let files = match parse_optional_files(args) {
        Ok(f) => f,
        Err(msg) => return tool_error(msg),
    };
    let commands = match parse_commands(args) {
        Ok(c) => c,
        Err(msg) => return tool_error(msg),
    };
    let ctx = parse_runtime_context(args);
    let result = run_platform_sim(&files, &commands, None, &ctx);
    match serde_json::to_value(&result) {
        Ok(val) => tool_result_json(&val),
        Err(err) => tool_error(format!(
            "Failed to serialize SAP Business AI Platform simulation result: {err}"
        )),
    }
}

fn handle_platform_sim_eval_route(args: &Value) -> Value {
    let files = match parse_required_files(args) {
        Ok(f) => f,
        Err(msg) => return tool_error(msg),
    };
    let Some(path) = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return tool_error("platform_sim_eval_route requires a non-empty 'path' string");
    };
    let method = args
        .get("method")
        .and_then(Value::as_str)
        .map(|m| m.trim().to_ascii_uppercase())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "GET".to_owned());
    let persona = args
        .get("persona")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let ctx = parse_runtime_context(args);
    let route_input = RouteEvalInput {
        method,
        path: path.to_owned(),
        persona,
        user: ctx.user.clone(),
        roles: ctx.roles.clone(),
        scopes: ctx.scopes.clone(),
    };
    let result = run_platform_sim(&files, &[], Some(route_input), &ctx);
    tool_result_json(&json!({
        "ok": result.ok,
        "routeEval": result.route_eval,
        "simulatedJwt": result.simulated_jwt,
        "diagnostics": result.diagnostics,
        "console": result.console,
    }))
}

fn handle_platform_sim_lint_mta(args: &Value) -> Value {
    let (file_name, content) = if let Some(yaml) = args.get("mtaYaml").and_then(Value::as_str) {
        let fname = args
            .get("fileName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("mta.yaml")
            .to_owned();
        (fname, yaml.to_owned())
    } else {
        let files = match parse_optional_files(args) {
            Ok(f) => f,
            Err(msg) => return tool_error(msg),
        };
        let Some(mta_file) = files.iter().find(|f| {
            let lower = f.name.to_ascii_lowercase();
            lower == "mta.yaml"
                || lower == "mta.yml"
                || lower.ends_with("/mta.yaml")
                || lower.ends_with("/mta.yml")
        }) else {
            return tool_error(
                "platform_sim_lint_mta requires either 'mtaYaml' or a workspace file named 'mta.yaml' / 'mta.yml'",
            );
        };
        (mta_file.name.clone(), mta_file.content.clone())
    };

    let (doc, graph) = parse_and_analyze_mta(&file_name, &content);
    let has_errors = graph
        .diagnostics
        .iter()
        .any(|d| d.severity == DiagnosticSeverity::Error);
    let ok = !has_errors && !graph.has_cycle && doc.is_some();

    tool_result_json(&json!({
        "ok": ok,
        "fileName": file_name,
        "document": doc,
        "graph": graph,
        "diagnostics": graph.diagnostics,
    }))
}

fn handle_platform_mesh_request(args: &Value) -> Value {
    let files = match parse_required_files(args) {
        Ok(f) => f,
        Err(msg) => return tool_error(msg),
    };
    let ctx = parse_runtime_context(args);
    let req = match parse_http_request(args, &ctx) {
        Ok(r) => r,
        Err(msg) => return tool_error(msg),
    };
    let persona = args
        .get("persona")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let res = run_mesh_request(&files, req, persona, &ctx);
    tool_result_json(&json!({
        "ok": res.ok,
        "response": res.response,
        "trace": res.trace,
        "console": res.console,
        "diagnostics": res.diagnostics,
        "vcapServices": res.vcap_services,
        "jwt": res.jwt,
        "fuelUsed": res.fuel_used,
    }))
}

fn handle_platform_list_starters(args: &Value) -> Value {
    let runtime_filter = args
        .get("runtime")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let include_files = args
        .get("includeFiles")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let raw = get_starter_templates_json();
    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(v) => v,
        Err(err) => {
            return tool_error(format!("Failed to parse starter template catalog: {err}"));
        }
    };

    let items: Vec<Value> = if let Some(arr) = parsed.as_array() {
        arr.clone()
    } else if let Some(arr) = parsed.get("starters").and_then(Value::as_array) {
        arr.clone()
    } else if let Some(arr) = parsed.get("templates").and_then(Value::as_array) {
        arr.clone()
    } else {
        vec![parsed]
    };

    let filtered: Vec<Value> = items
        .into_iter()
        .filter(|item| {
            let Some(ref wanted) = runtime_filter else {
                return true;
            };
            let candidate = item
                .get("runtime")
                .or_else(|| item.get("kind"))
                .and_then(Value::as_str)
                .map(str::to_ascii_lowercase);
            candidate.as_deref() == Some(wanted.as_str())
        })
        .map(|mut item| {
            if !include_files && let Some(obj) = item.as_object_mut() {
                let file_names: Vec<Value> = obj
                    .get("files")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(|f| f.get("name").cloned()).collect())
                    .unwrap_or_default();
                obj.remove("files");
                obj.insert("fileNames".to_owned(), Value::Array(file_names));
            }
            item
        })
        .collect();

    tool_result_json(&json!({
        "ok": true,
        "count": filtered.len(),
        "starters": filtered,
    }))
}

// ---------------------------------------------------------------------------
// Argument Parsing Helpers
// ---------------------------------------------------------------------------

fn parse_required_files(args: &Value) -> Result<Vec<WorkspaceFile>, String> {
    let Some(val) = args.get("files") else {
        return Err("Missing required 'files' array parameter".to_owned());
    };
    let files: Vec<WorkspaceFile> =
        serde_json::from_value(val.clone()).map_err(|e| format!("Invalid 'files' array: {e}"))?;
    if files.is_empty() {
        return Err("'files' array must contain at least one workspace file".to_owned());
    }
    Ok(files)
}

fn parse_optional_files(args: &Value) -> Result<Vec<WorkspaceFile>, String> {
    let Some(val) = args.get("files").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    serde_json::from_value(val.clone()).map_err(|e| format!("Invalid 'files' array: {e}"))
}

fn parse_python_files(args: &Value) -> Result<Vec<WorkspaceFile>, String> {
    if let Some(val) = args.get("files").filter(|v| !v.is_null()) {
        let files: Vec<WorkspaceFile> = serde_json::from_value(val.clone())
            .map_err(|e| format!("Invalid 'files' array: {e}"))?;
        if !files.is_empty() {
            return Ok(files);
        }
    }
    if let Some(code) = args.get("code").and_then(Value::as_str) {
        let file_name = args
            .get("fileName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("main.py")
            .to_owned();
        return Ok(vec![WorkspaceFile {
            name: file_name,
            lang: Some("python".to_owned()),
            content: code.to_owned(),
        }]);
    }
    Err("Provide either a non-empty 'files' array or a 'code' string".to_owned())
}

fn parse_commands(args: &Value) -> Result<Vec<String>, String> {
    if let Some(val) = args.get("commands").filter(|v| !v.is_null()) {
        let cmds: Vec<String> = serde_json::from_value(val.clone())
            .map_err(|e| format!("Invalid 'commands' array: {e}"))?;
        if !cmds.is_empty() {
            return Ok(cmds);
        }
    }
    if let Some(single) = args
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Ok(vec![single.to_owned()]);
    }
    Err("Provide either a non-empty 'commands' array or a 'command' string".to_owned())
}

fn parse_runtime_context(args: &Value) -> RuntimeContext {
    let mut ctx: RuntimeContext = args
        .get("context")
        .filter(|v| v.is_object())
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();

    if let Some(user) = args
        .get("user")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        ctx.user = Some(user.to_owned());
    }
    if let Some(roles) = args.get("roles").and_then(Value::as_array) {
        for r in roles.iter().filter_map(Value::as_str) {
            if !ctx.roles.iter().any(|existing| existing == r) {
                ctx.roles.push(r.to_owned());
            }
        }
    }
    if let Some(scopes) = args.get("scopes").and_then(Value::as_array) {
        for s in scopes.iter().filter_map(Value::as_str) {
            if !ctx.scopes.iter().any(|existing| existing == s) {
                ctx.scopes.push(s.to_owned());
            }
        }
    }
    if let Some(env_map) = args.get("env").and_then(Value::as_object) {
        for (k, v) in env_map {
            if let Some(sv) = v.as_str() {
                ctx.env.insert(k.clone(), sv.to_owned());
            }
        }
    }
    if let Some(max_fuel) = args.get("maxFuel").and_then(Value::as_u64) {
        ctx.max_fuel = Some(max_fuel);
    }

    ctx
}

fn parse_http_request(args: &Value, ctx: &RuntimeContext) -> Result<VirtualHttpRequest, String> {
    let Some(path) = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err("Missing required non-empty 'path' string".to_owned());
    };

    let method = args
        .get("method")
        .and_then(Value::as_str)
        .map(|m| m.trim().to_ascii_uppercase())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "GET".to_owned());

    let headers = parse_string_map(args.get("headers"));
    let query = parse_string_map(args.get("query"));

    let body = args.get("body").and_then(|v| match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => serde_json::to_string(other).ok(),
    });

    Ok(VirtualHttpRequest {
        method,
        path: path.to_owned(),
        headers,
        query,
        body,
        user: ctx.user.clone(),
        roles: ctx.roles.clone(),
        scopes: ctx.scopes.clone(),
    })
}

fn parse_string_map(value: Option<&Value>) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(obj) = value.and_then(Value::as_object) else {
        return out;
    };
    for (k, v) in obj {
        match v {
            Value::String(s) => {
                out.insert(k.clone(), s.clone());
            }
            Value::Number(n) => {
                out.insert(k.clone(), n.to_string());
            }
            Value::Bool(b) => {
                out.insert(k.clone(), b.to_string());
            }
            _ => {}
        }
    }
    out
}
