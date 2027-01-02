//! Stateless UTF-8 JSON facade for the **SAP Business AI Platform** multi-runtime
//! WebAssembly Playgrounds (CAP Node.js, Python AI/HANA, Platform Simulator, and Virtual Mesh).
//!
//! Zero OS, filesystem, or raw socket dependencies.

#![deny(unsafe_code)]

pub mod starters;

#[cfg(target_arch = "wasm32")]
#[allow(unsafe_code)]
pub mod wasm;

use sap_cap_playground::{
    CapWorkspaceRuntime, compile_cap_workspace, eval_cap_repl, import_external_service,
    run_cap_tests,
};
use sap_platform_mesh::{
    EventPipelineInput, run_event_mesh_pipeline, run_mcp_gateway, run_mesh_request,
};
use sap_platform_sim::{
    AppRouterEvalResult, MtaGraph, RouteEvalInput, run_cli_session, run_platform_sim,
};
use sap_playground_core::{
    NotebookCellInput, RuntimeContext, VirtualHttpRequest, WorkspaceFile, highlight_generic_source,
};
use sap_python_playground::{parse_ipynb, run_python_notebook, run_python_workspace};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Accepts either a persona string (`"admin"`) or a full frontend `PersonaInfo` object
/// (`{ id, user, roles, scopes }`).
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum PersonaInput {
    Id(String),
    Obj {
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        user: Option<String>,
        #[serde(default)]
        roles: Vec<String>,
        #[serde(default)]
        scopes: Vec<String>,
    },
}

impl PersonaInput {
    fn id(&self) -> Option<&str> {
        match self {
            Self::Id(s) => {
                let t = s.trim();
                if t.is_empty() { None } else { Some(t) }
            }
            Self::Obj { id, .. } => id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        }
    }

    fn apply_to_context(&self, ctx: &mut RuntimeContext) {
        if let Self::Obj {
            id,
            user,
            roles,
            scopes,
        } = self
        {
            if ctx.user.is_none() {
                ctx.user = user
                    .clone()
                    .or_else(|| id.as_ref().map(|p| format!("{p}@sap.example")));
            }
            for r in roles {
                if !ctx.roles.contains(r) {
                    ctx.roles.push(r.clone());
                }
            }
            for s in scopes {
                if !ctx.scopes.contains(s) {
                    ctx.scopes.push(s.clone());
                }
            }
        }
    }
}

/// Flexible HTTP request input accepting `body` as either a UTF-8 string or a JSON object/array.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HttpRequestInput {
    #[serde(default = "default_get")]
    method: String,
    #[serde(default = "default_root_path")]
    path: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    query: BTreeMap<String, String>,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    scopes: Vec<String>,
}

fn default_get() -> String {
    "GET".to_owned()
}

fn default_root_path() -> String {
    "/".to_owned()
}

impl HttpRequestInput {
    fn into_virtual(self) -> VirtualHttpRequest {
        let body = self.body.and_then(|v| match v {
            Value::Null => None,
            Value::String(s) => {
                if s.is_empty() {
                    None
                } else {
                    Some(s)
                }
            }
            other => Some(other.to_string()),
        });
        VirtualHttpRequest {
            method: self.method,
            path: self.path,
            headers: self.headers,
            query: self.query,
            body,
            user: self.user,
            roles: self.roles,
            scopes: self.scopes,
        }
    }
}

fn merge_context(
    mut ctx: RuntimeContext,
    persona: Option<&PersonaInput>,
    user: Option<String>,
    roles: Vec<String>,
    scopes: Vec<String>,
    max_fuel: Option<u64>,
) -> RuntimeContext {
    if let Some(p) = persona {
        p.apply_to_context(&mut ctx);
    }
    if ctx.user.is_none()
        && let Some(u) = user
        && !u.trim().is_empty()
    {
        ctx.user = Some(u);
    }
    for r in roles {
        if !ctx.roles.contains(&r) {
            ctx.roles.push(r);
        }
    }
    for s in scopes {
        if !ctx.scopes.contains(&s) {
            ctx.scopes.push(s);
        }
    }
    if ctx.max_fuel.is_none() {
        ctx.max_fuel = max_fuel;
    }
    // If persona id is anonymous, clear credentials so RBAC treats caller as unauthenticated
    if persona
        .and_then(PersonaInput::id)
        .is_some_and(|p| p.eq_ignore_ascii_case("anonymous"))
        || ctx
            .user
            .as_deref()
            .is_some_and(|u| u.eq_ignore_ascii_case("anonymous"))
    {
        ctx.user = Some("anonymous".to_owned());
        ctx.roles.clear();
        ctx.scopes.clear();
    }
    ctx
}

fn err_json(msg: impl Into<String>) -> String {
    json!({
        "ok": false,
        "error": msg.into()
    })
    .to_string()
}

// ---------------------------------------------------------------------------
// 1. runCapWorkspaceJson
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunCapRequest {
    #[serde(default)]
    files: Vec<WorkspaceFile>,
    #[serde(default)]
    request: Option<HttpRequestInput>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    query: BTreeMap<String, String>,
    #[serde(default)]
    context: RuntimeContext,
    #[serde(default)]
    persona: Option<PersonaInput>,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    max_fuel: Option<u64>,
}

/// Compile and execute an OData V4 HTTP request against a CAP Node.js workspace.
///
/// Response shape:
/// `{ ok, response, console, diagnostics, csn, ddl: { sqlite, hana }, edmx, entities, fuelUsed }`
#[must_use]
pub fn run_cap_workspace_json(req_json: &str) -> String {
    let req: RunCapRequest = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(e) => return err_json(format!("invalid runCapWorkspace request JSON: {e}")),
    };

    let ctx = merge_context(
        req.context,
        req.persona.as_ref(),
        req.user,
        req.roles,
        req.scopes,
        req.max_fuel,
    );

    let mut rt = CapWorkspaceRuntime::compile(&req.files);
    let default_path = rt
        .compile_result()
        .services
        .first()
        .map(|s| {
            if let Some(ent) = s.entity_sets.first() {
                format!("{}/{}", s.path.trim_end_matches('/'), ent)
            } else {
                s.path.clone()
            }
        })
        .unwrap_or_else(|| "/".to_owned());

    let http_req = if let Some(r) = req.request {
        r.into_virtual()
    } else {
        HttpRequestInput {
            method: req.method.unwrap_or_else(default_get),
            path: req.path.unwrap_or(default_path),
            headers: req.headers,
            query: req.query,
            body: req.body,
            user: None,
            roles: Vec::new(),
            scopes: Vec::new(),
        }
        .into_virtual()
    };

    let edmx = combine_service_edmx(&rt.compile_result().services);
    let entities = collect_entity_names(&rt.compile_result().model);
    let run = rt.handle_request(http_req, &ctx, None);

    let payload = json!({
        "ok": run.ok,
        "response": run.response,
        "console": run.console,
        "diagnostics": run.diagnostics,
        "csn": run.csn.unwrap_or_else(|| json!({})),
        "ddl": {
            "sqlite": run.sqlite_ddl.unwrap_or_default(),
            "hana": run.hana_ddl.unwrap_or_default(),
        },
        "edmx": edmx,
        "entities": entities,
        "fuelUsed": run.fuel_used,
    });
    serde_json::to_string(&payload).unwrap_or_else(|e| err_json(e.to_string()))
}

// ---------------------------------------------------------------------------
// 2. compileCapCdsJson
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CompileCapRequest {
    #[serde(default)]
    files: Vec<WorkspaceFile>,
}

/// Compile CAP CDS files into CSN, SQLite DDL, SAP HANA Cloud DDL, OData V4 EDMX, and diagnostics.
///
/// Response shape:
/// `{ ok, csn, ddl: { sqlite, hana }, edmx, diagnostics, entities, services }`
#[must_use]
pub fn compile_cap_cds_json(req_json: &str) -> String {
    let req: CompileCapRequest = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(e) => return err_json(format!("invalid compileCapCds request JSON: {e}")),
    };

    let compiled = compile_cap_workspace(&req.files);
    let edmx = combine_service_edmx(&compiled.services);
    let entities = collect_entity_names(&compiled.model);
    let services: Vec<String> = compiled
        .services
        .iter()
        .map(|s| format!("{} ({})", s.name, s.path))
        .collect();

    let payload = json!({
        "ok": compiled.ok,
        "csn": compiled.csn,
        "ddl": {
            "sqlite": compiled.sqlite_ddl,
            "hana": compiled.hana_ddl,
        },
        "edmx": edmx,
        "xsuaaJson": compiled.xsuaa_json,
        "diagnostics": compiled.diagnostics,
        "entities": entities,
        "services": services,
    });
    serde_json::to_string(&payload).unwrap_or_else(|e| err_json(e.to_string()))
}

fn combine_service_edmx(services: &[sap_cap_playground::MountedServiceInfo]) -> String {
    if services.len() == 1 {
        services[0].edmx_metadata.clone()
    } else {
        services
            .iter()
            .map(|s| s.edmx_metadata.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn collect_entity_names(model: &sap_cap_playground::CdsModel) -> Vec<String> {
    let mut names: Vec<String> = model.entities.keys().cloned().collect();
    if names.is_empty() {
        for svc in model.services.values() {
            for ent in &svc.entities {
                names.push(ent.name.clone());
            }
        }
    }
    names
}

// ---------------------------------------------------------------------------
// 3. runPythonWorkspaceJson
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunPythonRequest {
    #[serde(default)]
    files: Vec<WorkspaceFile>,
    #[serde(default)]
    entry_file: Option<String>,
    #[serde(default)]
    vcap_services: Option<Value>,
    #[serde(default)]
    context: RuntimeContext,
    #[serde(default)]
    persona: Option<PersonaInput>,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    max_fuel: Option<u64>,
}

/// Execute a Python 3 workspace with SAP HANA Cloud, hana_ml, SAP Generative AI Hub,
/// AI Core SDK, and Cloud Foundry shims inside the fuel-capped sandbox VM.
///
/// Response shape:
/// `{ ok, console, diagnostics, tables, fuelUsed, error }`
#[must_use]
pub fn run_python_workspace_json(req_json: &str) -> String {
    let req: RunPythonRequest = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(e) => return err_json(format!("invalid runPythonWorkspace request JSON: {e}")),
    };

    let ctx = merge_context(
        req.context,
        req.persona.as_ref(),
        req.user,
        req.roles,
        req.scopes,
        req.max_fuel,
    );

    let res = run_python_workspace(
        &req.files,
        req.entry_file.as_deref(),
        &ctx,
        req.vcap_services.as_ref(),
        None,
    );

    let payload = json!({
        "ok": res.ok,
        "console": res.console,
        "diagnostics": res.diagnostics,
        "tables": res.tables,
        "fuelUsed": res.fuel_used,
        "error": res.error,
    });
    serde_json::to_string(&payload).unwrap_or_else(|e| err_json(e.to_string()))
}

// ---------------------------------------------------------------------------
// 4. runPlatformSimJson
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunPlatformSimRequest {
    #[serde(default)]
    files: Vec<WorkspaceFile>,
    #[serde(default)]
    commands: Vec<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default, alias = "routeRequest")]
    route_req: Option<RouteEvalInput>,
    #[serde(default)]
    route_path: Option<String>,
    #[serde(default)]
    route_method: Option<String>,
    #[serde(default)]
    context: RuntimeContext,
    #[serde(default)]
    persona: Option<PersonaInput>,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    scopes: Vec<String>,
}

/// Simulate SAP Business AI Platform topology, `btp`/`cf`/`mbt` CLI commands,
/// `mta.yaml` dependency analysis, `xs-security.json` JWT minting, and `xs-app.json` AppRouter traces.
///
/// Response shape:
/// `{ ok, console, diagnostics, topology, vcapServices, vcapApplication, mtaGraph, routeTrace, jwt, events, auditLog }`
#[must_use]
pub fn run_platform_sim_json(req_json: &str) -> String {
    let req: RunPlatformSimRequest = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(e) => return err_json(format!("invalid runPlatformSim request JSON: {e}")),
    };

    let persona_id = req
        .persona
        .as_ref()
        .and_then(PersonaInput::id)
        .map(str::to_owned);
    let ctx = merge_context(
        req.context,
        req.persona.as_ref(),
        req.user,
        req.roles,
        req.scopes,
        None,
    );

    let mut commands = req.commands;
    if let Some(cmd_str) = req.command {
        for part in split_cli_string(&cmd_str) {
            commands.push(part);
        }
    }

    let route_req = req.route_req.or_else(|| {
        req.route_path.as_deref().and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return None;
            }
            let (method, path) = parse_method_and_path(trimmed, req.route_method.as_deref());
            Some(RouteEvalInput {
                method,
                path,
                persona: persona_id.clone(),
                user: ctx.user.clone(),
                roles: ctx.roles.clone(),
                scopes: ctx.scopes.clone(),
            })
        })
    });

    let sim = run_platform_sim(&req.files, &commands, route_req, &ctx);

    let mta_graph_json = sim.mta_graph.as_ref().map(format_mta_graph_json);
    let route_trace_json = sim.route_eval.as_ref().map(format_route_trace_json);
    let jwt_json = sim
        .simulated_jwt
        .as_ref()
        .and_then(|j| serde_json::to_value(j).ok());

    let events: Vec<Value> = sim
        .topology
        .event_mesh_topics
        .iter()
        .map(|ev| {
            json!({
                "timestamp": "2027-01-01T00:00:00Z",
                "type": ev.topic,
                "source": ev.namespace,
                "detail": ev.last_event.clone().unwrap_or_else(|| {
                    format!("{} event(s) published on {}", ev.published_count, ev.topic)
                }),
                "topic": ev.topic,
                "namespace": ev.namespace,
                "publishedCount": ev.published_count,
                "subscribers": ev.subscribers,
            })
        })
        .collect();

    let audit_log: Vec<Value> = sim
        .topology
        .audit_log
        .iter()
        .map(|entry| {
            json!({
                "seq": entry.seq,
                "timestamp": entry.timestamp,
                "actor": entry.actor,
                "action": entry.action,
                "target": entry.target,
                "resource": entry.target,
                "outcome": entry.outcome,
                "detail": entry.detail,
            })
        })
        .collect();

    let payload = json!({
        "ok": sim.ok,
        "console": sim.console,
        "diagnostics": sim.diagnostics,
        "topology": sim.topology,
        "vcapServices": sim.vcap_services,
        "vcapApplication": sim.vcap_application,
        "mtaGraph": mta_graph_json,
        "routeTrace": route_trace_json,
        "jwt": jwt_json,
        "events": events,
        "auditLog": audit_log,
    });
    serde_json::to_string(&payload).unwrap_or_else(|e| err_json(e.to_string()))
}

fn split_cli_string(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines() {
        for piece in line.split("&&") {
            let trimmed = piece.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('#') {
                out.push(trimmed.to_owned());
            }
        }
    }
    out
}

fn parse_method_and_path(raw: &str, explicit_method: Option<&str>) -> (String, String) {
    if let Some((first, rest)) = raw.split_once(char::is_whitespace) {
        let up = first.trim().to_ascii_uppercase();
        if matches!(up.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
            return (up, rest.trim().to_owned());
        }
    }
    (
        explicit_method
            .map(|m| m.trim().to_ascii_uppercase())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(default_get),
        raw.to_owned(),
    )
}

fn format_mta_graph_json(graph: &MtaGraph) -> Value {
    let nodes: Vec<Value> = graph
        .nodes
        .iter()
        .map(|n| {
            json!({
                "id": n.id,
                "name": n.label,
                "label": n.label,
                "kind": n.kind,
                "type": n.node_type,
                "nodeType": n.node_type,
                "path": n.path,
                "service": n.service,
                "servicePlan": n.service_plan,
            })
        })
        .collect();
    let edges: Vec<Value> = graph
        .edges
        .iter()
        .map(|e| {
            json!({
                "from": e.from,
                "to": e.to,
                "label": e.via_provides.clone().unwrap_or_else(|| e.relation.clone()),
                "relation": e.relation,
                "viaProvides": e.via_provides,
            })
        })
        .collect();
    json!({
        "id": graph.id,
        "version": graph.version,
        "schemaVersion": graph.schema_version,
        "nodes": nodes,
        "edges": edges,
        "deployOrder": graph.deploy_order,
        "hasCycle": graph.has_cycle,
    })
}

fn format_route_trace_json(eval: &AppRouterEvalResult) -> Value {
    let steps: Vec<Value> = eval
        .steps
        .iter()
        .map(|s| {
            json!({
                "routeIndex": s.route_index,
                "rule": format!("Route #{}", s.route_index),
                "source": s.source,
                "matched": s.matched,
                "detail": s.reason,
                "captures": s.captures,
                "target": if s.matched { eval.rewritten_target.clone() } else { None },
                "destination": if s.matched { eval.destination_name.clone() } else { None },
                "service": if s.matched { eval.service.clone() } else { None },
                "authenticationType": if s.matched { eval.authentication_type.clone() } else { None },
                "status": if s.matched { Some(eval.status) } else { None },
            })
        })
        .collect();

    let matched_route = eval.matched_route_index.map(|idx| {
        json!({
            "rule": format!("Route #{idx}"),
            "source": eval.steps.get(idx).map(|s| s.source.clone()),
            "target": eval.rewritten_target,
            "destination": eval.destination_name,
            "service": eval.service,
            "localDir": eval.local_dir,
            "authenticationType": eval.authentication_type,
            "scope": eval.required_scopes.join(", "),
            "matched": true,
            "status": eval.status,
            "detail": eval.decision,
        })
    });

    json!({
        "status": eval.status,
        "decision": eval.decision,
        "method": eval.method,
        "requestPath": eval.original_path,
        "originalPath": eval.original_path,
        "allowed": eval.status == 200,
        "reason": eval.trace.last().cloned().unwrap_or_else(|| eval.decision.clone()),
        "matchedRouteIndex": eval.matched_route_index,
        "matchedRoute": matched_route,
        "rewrittenTarget": eval.rewritten_target,
        "targetType": eval.target_type,
        "destinationName": eval.destination_name,
        "resolvedDestination": eval.resolved_destination,
        "localDir": eval.local_dir,
        "service": eval.service,
        "authenticationType": eval.authentication_type,
        "requiredScopes": eval.required_scopes,
        "grantedScopes": eval.granted_scopes,
        "missingScopes": eval.missing_scopes,
        "csrfProtection": eval.csrf_protection,
        "steps": steps,
        "trace": eval.trace,
    })
}

// ---------------------------------------------------------------------------
// 5. runMeshRequestJson
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunMeshRequest {
    #[serde(default)]
    files: Vec<WorkspaceFile>,
    #[serde(default)]
    request: Option<HttpRequestInput>,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    query: BTreeMap<String, String>,
    #[serde(default)]
    persona: Option<PersonaInput>,
    #[serde(default)]
    context: RuntimeContext,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    max_fuel: Option<u64>,
}

/// Execute an end-to-end request across the Virtual SAP Business AI Platform Mesh.
///
/// Response shape:
/// `{ ok, response, trace, console, diagnostics, vcapServices, jwt, fuelUsed }`
#[must_use]
pub fn run_mesh_request_json(req_json: &str) -> String {
    let req: RunMeshRequest = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(e) => return err_json(format!("invalid runMeshRequest request JSON: {e}")),
    };

    let persona_id = req
        .persona
        .as_ref()
        .and_then(PersonaInput::id)
        .map(str::to_owned);
    let ctx = merge_context(
        req.context,
        req.persona.as_ref(),
        req.user,
        req.roles,
        req.scopes,
        req.max_fuel,
    );

    let http_req = if let Some(r) = req.request {
        r.into_virtual()
    } else {
        HttpRequestInput {
            method: req.method.unwrap_or_else(default_get),
            path: req.path.unwrap_or_else(default_root_path),
            headers: req.headers,
            query: req.query,
            body: req.body,
            user: None,
            roles: Vec::new(),
            scopes: Vec::new(),
        }
        .into_virtual()
    };

    let res = run_mesh_request(&req.files, http_req, persona_id.as_deref(), &ctx);
    serde_json::to_string(&res).unwrap_or_else(|e| err_json(e.to_string()))
}

// ---------------------------------------------------------------------------
// 6. highlightSourceJson
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HighlightRequest {
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    file_name: Option<String>,
    #[serde(default, alias = "source")]
    content: String,
}

/// Fast UTF-16 syntax highlighter for CDS, JS, Python, YAML, JSON, and Shell.
///
/// Accepts `{ fileName, content }` OR `{ lang, source }`.
/// Response shape: `{ spans }`
#[must_use]
pub fn highlight_source_json(req_json: &str) -> String {
    let req: HighlightRequest = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(e) => {
            return json!({
                "ok": false,
                "spans": [],
                "error": format!("invalid highlightSource request JSON: {e}"),
            })
            .to_string();
        }
    };

    let lang = req
        .lang
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| infer_lang_from_filename(req.file_name.as_deref().unwrap_or("")));

    let spans = highlight_generic_source(&lang, &req.content);
    serde_json::to_string(&json!({ "spans": spans })).unwrap_or_else(|e| err_json(e.to_string()))
}

fn infer_lang_from_filename(file_name: &str) -> String {
    let lower = file_name.trim().to_ascii_lowercase();
    if lower.ends_with(".cds") {
        "cds".to_owned()
    } else if lower.ends_with(".js") || lower.ends_with(".mjs") || lower.ends_with(".cjs") {
        "js".to_owned()
    } else if lower.ends_with(".ts") {
        "ts".to_owned()
    } else if lower.ends_with(".py") {
        "python".to_owned()
    } else if lower.ends_with(".yaml") || lower.ends_with(".yml") {
        "yaml".to_owned()
    } else if lower.ends_with(".json") {
        "json".to_owned()
    } else if lower.ends_with(".sh") || lower.ends_with(".bash") {
        "sh".to_owned()
    } else {
        "cds".to_owned()
    }
}

// ---------------------------------------------------------------------------
// 7. getStarterTemplatesJson
// ---------------------------------------------------------------------------

/// Return all curated starter templates for CAP, Python, SAP Business AI Platform Simulator, and Mesh.
///
/// Response shape: `{ templates }`
#[must_use]
pub fn get_starter_templates_json() -> String {
    let templates = starters::get_starter_templates();
    serde_json::to_string(&json!({ "templates": templates }))
        .unwrap_or_else(|e| err_json(e.to_string()))
}

// ---------------------------------------------------------------------------
// 8. runPlatformCliSessionJson
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunPlatformCliSessionRequest {
    #[serde(default)]
    files: Vec<WorkspaceFile>,
    #[serde(default)]
    history: Vec<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    complete_prefix: Option<String>,
    #[serde(default)]
    context: RuntimeContext,
    #[serde(default)]
    persona: Option<PersonaInput>,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    scopes: Vec<String>,
}

/// Execute a stateful interactive CLI session (`btp`, `cf`, `mbt`, `curl`, `jq`, `kubectl`,
/// `hana-cli`, `aem`, and shell builtins) with optional Tab auto-completion.
///
/// Response shape:
/// `{ ok, cwd, prompt, lines: [{ text, ansiKind }], completions, topology, vcapServices, vcapApplication, mtaGraph, events, auditLog }`
#[must_use]
pub fn run_platform_cli_session_json(req_json: &str) -> String {
    let req: RunPlatformCliSessionRequest = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(e) => return err_json(format!("invalid runPlatformCliSession request JSON: {e}")),
    };

    let ctx = merge_context(
        req.context,
        req.persona.as_ref(),
        req.user,
        req.roles,
        req.scopes,
        None,
    );

    let res = run_cli_session(
        &req.files,
        &req.history,
        req.command.as_deref(),
        req.complete_prefix.as_deref(),
        &ctx,
    );

    let mta_graph_json = res.mta_graph.as_ref().map(format_mta_graph_json);
    let payload = json!({
        "ok": res.ok,
        "cwd": res.cwd,
        "prompt": res.prompt,
        "lines": res.lines,
        "completions": res.completions,
        "topology": res.topology,
        "vcapServices": res.vcap_services,
        "vcapApplication": res.vcap_application,
        "mtaGraph": mta_graph_json,
        "events": res.events,
        "auditLog": res.audit_log,
    });
    serde_json::to_string(&payload).unwrap_or_else(|e| err_json(e.to_string()))
}

// ---------------------------------------------------------------------------
// 9. runPythonNotebookJson
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunPythonNotebookRequest {
    #[serde(default)]
    files: Vec<WorkspaceFile>,
    #[serde(default)]
    cells: Vec<NotebookCellInput>,
    #[serde(default)]
    ipynb: Option<String>,
    #[serde(default)]
    run_up_to_index: Option<usize>,
    #[serde(default)]
    context: RuntimeContext,
    #[serde(default)]
    vcap_services: Option<Value>,
    #[serde(default)]
    persona: Option<PersonaInput>,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    max_fuel: Option<u64>,
}

/// Execute a stateful Jupyter-style Python 3 notebook (SPARQL 1.1 Knowledge Graph,
/// Vector Engine, hana_ml PAL & UnifiedReport, CrewAI, LangGraph, SAP RPT-1, A2A)
/// against a single persistent sandbox VM.
///
/// Response shape:
/// `{ ok, cells, totalFuelUsed, diagnostics }`
#[must_use]
pub fn run_python_notebook_json(req_json: &str) -> String {
    let req: RunPythonNotebookRequest = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(e) => return err_json(format!("invalid runPythonNotebook request JSON: {e}")),
    };

    let cells = if !req.cells.is_empty() {
        req.cells
    } else if let Some(ref raw_ipynb) = req.ipynb {
        match parse_ipynb(raw_ipynb) {
            Ok(c) => c,
            Err(e) => return err_json(e),
        }
    } else if let Some(nb_file) = req
        .files
        .iter()
        .find(|f| f.name.to_ascii_lowercase().ends_with(".ipynb"))
    {
        match parse_ipynb(&nb_file.content) {
            Ok(c) => c,
            Err(e) => return err_json(e),
        }
    } else {
        Vec::new()
    };

    let ctx = merge_context(
        req.context,
        req.persona.as_ref(),
        req.user,
        req.roles,
        req.scopes,
        req.max_fuel,
    );

    let res = run_python_notebook(
        &req.files,
        &cells,
        req.run_up_to_index,
        &ctx,
        req.vcap_services.as_ref(),
        None,
    );

    let payload = json!({
        "ok": res.ok,
        "cells": res.cells,
        "totalFuelUsed": res.total_fuel_used,
        "diagnostics": res.diagnostics,
    });
    serde_json::to_string(&payload).unwrap_or_else(|e| err_json(e.to_string()))
}

// ---------------------------------------------------------------------------
// 10. runCapTestSuiteJson
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunCapTestSuiteRequest {
    #[serde(default)]
    files: Vec<WorkspaceFile>,
    #[serde(default)]
    test_file: Option<String>,
    #[serde(default)]
    context: RuntimeContext,
    #[serde(default)]
    persona: Option<PersonaInput>,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    max_fuel: Option<u64>,
}

/// Execute a CAP `cds.test()` suite (`test/*.test.js`) against a compiled CAP workspace.
///
/// Response shape:
/// `{ ok, testFile, total, passed, failed, cases, console, diagnostics, fuelUsed }`
#[must_use]
pub fn run_cap_test_suite_json(req_json: &str) -> String {
    let req: RunCapTestSuiteRequest = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(e) => return err_json(format!("invalid runCapTestSuite request JSON: {e}")),
    };

    let ctx = merge_context(
        req.context,
        req.persona.as_ref(),
        req.user,
        req.roles,
        req.scopes,
        req.max_fuel,
    );

    let res = run_cap_tests(
        &req.files,
        req.test_file.as_deref().unwrap_or(""),
        &ctx,
        None,
    );

    let payload = json!({
        "ok": res.ok,
        "testFile": res.test_file,
        "total": res.total,
        "passed": res.passed,
        "failed": res.failed,
        "cases": res.cases,
        "console": res.console,
        "diagnostics": res.diagnostics,
        "fuelUsed": res.fuel_used,
    });
    serde_json::to_string(&payload).unwrap_or_else(|e| err_json(e.to_string()))
}

// ---------------------------------------------------------------------------
// 11. runCapReplJson
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunCapReplRequest {
    #[serde(default)]
    files: Vec<WorkspaceFile>,
    #[serde(default)]
    history: Vec<String>,
    #[serde(default)]
    line: String,
    #[serde(default)]
    context: RuntimeContext,
    #[serde(default)]
    persona: Option<PersonaInput>,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    max_fuel: Option<u64>,
}

/// Evaluate an interactive `cds repl` expression/statement (replaying `history`) against a CAP workspace.
///
/// Response shape:
/// `{ ok, output, value, console, diagnostics, fuelUsed }`
#[must_use]
pub fn run_cap_repl_json(req_json: &str) -> String {
    let req: RunCapReplRequest = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(e) => return err_json(format!("invalid runCapRepl request JSON: {e}")),
    };

    let ctx = merge_context(
        req.context,
        req.persona.as_ref(),
        req.user,
        req.roles,
        req.scopes,
        req.max_fuel,
    );

    let res = eval_cap_repl(&req.files, &req.history, &req.line, &ctx, None);

    let payload = json!({
        "ok": res.ok,
        "output": res.formatted,
        "value": res.value,
        "console": res.console,
        "diagnostics": res.diagnostics,
        "fuelUsed": res.fuel_used,
    });
    serde_json::to_string(&payload).unwrap_or_else(|e| err_json(e.to_string()))
}

// ---------------------------------------------------------------------------
// 12. importCapExternalJson
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportCapExternalRequest {
    file_name: String,
    content: String,
}

/// Convert an external OData V2/V4 EDMX XML or OpenAPI 3.x JSON specification into a CAP CDS
/// external service definition (`srv/external/<Name>.cds`).
///
/// Response shape:
/// `{ ok, cdsFileName, cdsContent, entities, diagnostics }`
#[must_use]
pub fn import_cap_external_json(req_json: &str) -> String {
    let req: ImportCapExternalRequest = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(e) => return err_json(format!("invalid importCapExternal request JSON: {e}")),
    };

    let res = import_external_service(&req.file_name, &req.content);
    let payload = json!({
        "ok": res.ok,
        "cdsFileName": res.cds_file_name,
        "cdsContent": res.cds_content,
        "entities": res.entities,
        "diagnostics": res.diagnostics,
    });
    serde_json::to_string(&payload).unwrap_or_else(|e| err_json(e.to_string()))
}

// ---------------------------------------------------------------------------
// 13. runMcpGatewayJson
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunMcpGatewayRequest {
    #[serde(default)]
    files: Vec<WorkspaceFile>,
    #[serde(default = "default_tools_list")]
    method: String,
    #[serde(default)]
    tool_name: Option<String>,
    #[serde(default)]
    arguments: Option<Value>,
    #[serde(default)]
    persona: Option<PersonaInput>,
    #[serde(default)]
    context: RuntimeContext,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    max_fuel: Option<u64>,
}

fn default_tools_list() -> String {
    "tools/list".to_owned()
}

/// Simulate a Model Context Protocol (MCP) Gateway exposing CAP CDS OData V4 services as MCP tools.
///
/// Response shape:
/// `{ ok, tools, result, trace, diagnostics }`
#[must_use]
pub fn run_mcp_gateway_json(req_json: &str) -> String {
    let req: RunMcpGatewayRequest = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(e) => return err_json(format!("invalid runMcpGateway request JSON: {e}")),
    };

    let persona_id = req
        .persona
        .as_ref()
        .and_then(PersonaInput::id)
        .map(str::to_owned);
    let ctx = merge_context(
        req.context,
        req.persona.as_ref(),
        req.user,
        req.roles,
        req.scopes,
        req.max_fuel,
    );

    let res = run_mcp_gateway(
        &req.files,
        &req.method,
        req.tool_name.as_deref(),
        req.arguments.as_ref(),
        persona_id.as_deref(),
        &ctx,
    );

    let payload = json!({
        "ok": res.ok,
        "tools": res.tools,
        "result": res.result,
        "trace": res.trace,
        "diagnostics": res.diagnostics,
    });
    serde_json::to_string(&payload).unwrap_or_else(|e| err_json(e.to_string()))
}

// ---------------------------------------------------------------------------
// 14. runEventMeshPipelineJson
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunEventMeshPipelineRequest {
    #[serde(default)]
    files: Vec<WorkspaceFile>,
    event: EventPipelineInput,
    #[serde(default)]
    query_after: Option<String>,
    #[serde(default)]
    context: RuntimeContext,
    #[serde(default)]
    persona: Option<PersonaInput>,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default)]
    max_fuel: Option<u64>,
}

/// Publish a CloudEvent v1.0 through SAP Integration Suite, advanced event mesh, execute
/// matching workspace subscribers, and optionally verify live SAP HANA Cloud Vector Engine grounding.
///
/// Response shape:
/// `{ ok, event, matchedSubscribers, ragResult, trace, diagnostics }`
#[must_use]
pub fn run_event_mesh_pipeline_json(req_json: &str) -> String {
    let req: RunEventMeshPipelineRequest = match serde_json::from_str(req_json) {
        Ok(r) => r,
        Err(e) => return err_json(format!("invalid runEventMeshPipeline request JSON: {e}")),
    };

    let ctx = merge_context(
        req.context,
        req.persona.as_ref(),
        req.user,
        req.roles,
        req.scopes,
        req.max_fuel,
    );

    let res = run_event_mesh_pipeline(&req.files, req.event, req.query_after.as_deref(), &ctx);

    let payload = json!({
        "ok": res.ok,
        "event": res.event,
        "matchedSubscribers": res.matched_subscribers,
        "ragResult": res.rag_result,
        "trace": res.trace,
        "diagnostics": res.diagnostics,
    });
    serde_json::to_string(&payload).unwrap_or_else(|e| err_json(e.to_string()))
}

// ---------------------------------------------------------------------------
// Comprehensive Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starter_templates_cover_all_four_runtimes_without_btp_branding() {
        let raw = get_starter_templates_json();
        assert!(
            !raw.contains("BTP"),
            "starter templates must use SAP Business AI Platform naming, never BTP"
        );
        let parsed: Value = serde_json::from_str(&raw).expect("valid JSON");
        let templates = parsed["templates"].as_array().expect("templates array");
        assert!(templates.len() >= 4);

        for runtime in ["cap", "python", "platform", "mesh"] {
            assert!(
                templates.iter().any(|t| t["runtime"] == runtime),
                "missing starter template for runtime '{runtime}'"
            );
        }
    }

    #[test]
    fn run_and_compile_cap_workspace_json_match_exact_response_shapes() {
        let starters = starters::get_starter_templates();
        let cap_starter = starters
            .iter()
            .find(|s| s.id == "cap-bookshop")
            .expect("cap-bookshop starter");

        // compileCapCdsJson
        let compile_raw = compile_cap_cds_json(&json!({ "files": cap_starter.files }).to_string());
        let compiled: Value = serde_json::from_str(&compile_raw).expect("valid compile JSON");
        assert_eq!(compiled["ok"], true);
        assert!(compiled["csn"]["definitions"].is_object());
        assert!(
            compiled["ddl"]["sqlite"]
                .as_str()
                .unwrap()
                .contains("CREATE TABLE")
        );
        assert!(
            compiled["ddl"]["hana"]
                .as_str()
                .unwrap()
                .contains("CREATE COLUMN TABLE")
        );
        assert!(compiled["edmx"].as_str().unwrap().contains("<edmx:Edmx"));
        assert!(compiled["entities"].as_array().unwrap().len() >= 3);
        assert!(!compiled["services"].as_array().unwrap().is_empty());

        // runCapWorkspaceJson with PersonaInfo object (as sent by app/platform-playground)
        let run_req = json!({
            "files": cap_starter.files,
            "request": {
                "method": "GET",
                "path": "/odata/v4/catalog/Books?$top=2&$orderby=ID asc"
            },
            "persona": {
                "id": "admin",
                "user": "admin@sap.example",
                "roles": ["admin"],
                "scopes": []
            },
            "maxFuel": 200000
        });
        let run_raw = run_cap_workspace_json(&run_req.to_string());
        let run: Value = serde_json::from_str(&run_raw).expect("valid run JSON");
        assert_eq!(run["ok"], true);
        assert_eq!(run["response"]["status"], 200);
        assert_eq!(
            run["response"]["json"]["value"].as_array().unwrap().len(),
            2
        );
        assert!(run["ddl"]["sqlite"].is_string());
        assert!(run["ddl"]["hana"].is_string());
        assert!(run["edmx"].is_string());
        assert!(run["entities"].is_array());
        assert!(run["fuelUsed"].is_u64());
    }

    #[test]
    fn run_python_workspace_json_executes_hana_rag_starter() {
        let starters = starters::get_starter_templates();
        let py_starter = starters
            .iter()
            .find(|s| s.id == "python-hana-rag")
            .expect("python-hana-rag starter");

        let raw = run_python_workspace_json(
            &json!({
                "files": py_starter.files,
                "entryFile": "main.py",
                "persona": "developer"
            })
            .to_string(),
        );
        let res: Value = serde_json::from_str(&raw).expect("valid python JSON");
        assert_eq!(res["ok"], true, "python failed: {res}");
        assert!(res["console"].as_array().unwrap().len() >= 2);
        assert!(res["tables"].is_array());
        assert!(res["fuelUsed"].as_u64().unwrap() > 0);
        assert!(res["error"].is_null());
    }

    #[test]
    fn run_platform_sim_json_handles_command_string_and_route_trace() {
        let starters = starters::get_starter_templates();
        let sim_starter = starters
            .iter()
            .find(|s| s.id == "platform-mta-security")
            .expect("platform-mta-security starter");

        let raw = run_platform_sim_json(
            &json!({
                "files": sim_starter.files,
                "command": "mbt build && cf deploy mta_archives/bookshop-mta_1.0.0.mtar && cf apps",
                "routePath": "GET /api/catalog/Books",
                "persona": {
                    "id": "admin",
                    "user": "admin@sap.example",
                    "roles": ["admin"],
                    "scopes": []
                }
            })
            .to_string(),
        );
        let res: Value = serde_json::from_str(&raw).expect("valid platform sim JSON");
        assert_eq!(res["ok"], true, "platform sim failed: {res}");
        assert!(res["topology"].is_object());
        assert!(res["vcapServices"].is_object());
        assert!(res["vcapApplication"].is_object());
        assert!(res["mtaGraph"]["deployOrder"].is_array());
        assert_eq!(res["routeTrace"]["allowed"], true);
        assert_eq!(res["routeTrace"]["status"], 200);
        assert!(res["jwt"]["claims"].is_object());
        assert!(res["events"].is_array());
        assert!(res["auditLog"].is_array());
    }

    #[test]
    fn run_mesh_request_json_executes_approuter_cap_abap_starter() {
        let starters = starters::get_starter_templates();
        let mesh_starter = starters
            .iter()
            .find(|s| s.id == "mesh-approuter-cap-abap")
            .expect("mesh starter");

        let raw = run_mesh_request_json(
            &json!({
                "files": mesh_starter.files,
                "request": {
                    "method": "GET",
                    "path": "/api/admin/getFlights(carrier='LH')"
                },
                "persona": "admin"
            })
            .to_string(),
        );
        let res: Value = serde_json::from_str(&raw).expect("valid mesh JSON");
        assert_eq!(res["ok"], true, "mesh failed: {res}");
        assert_eq!(res["response"]["status"], 200);
        let hops = res["trace"]["hops"].as_array().expect("hops");
        assert_eq!(hops.len(), 6);
        assert!(res["vcapServices"].is_object());
        assert!(res["jwt"].is_object());
        assert!(res["fuelUsed"].is_u64());
    }

    #[test]
    fn highlight_source_json_supports_both_file_name_and_lang_schemas() {
        let a: Value = serde_json::from_str(&highlight_source_json(
            &json!({
                "fileName": "db/schema.cds",
                "content": "@requires: 'admin'\nentity Books { key ID : UUID; }"
            })
            .to_string(),
        ))
        .unwrap();
        assert!(!a["spans"].as_array().unwrap().is_empty());

        let b: Value = serde_json::from_str(&highlight_source_json(
            &json!({
                "lang": "python",
                "source": "def greet(name):\n    return f'Hello {name}'\n"
            })
            .to_string(),
        ))
        .unwrap();
        assert!(!b["spans"].as_array().unwrap().is_empty());
    }

    #[test]
    fn all_json_facades_handle_malformed_json_without_panicking() {
        for raw in [
            run_cap_workspace_json("{not valid json"),
            compile_cap_cds_json("<<<bad>>>"),
            run_python_workspace_json(""),
            run_platform_sim_json("{"),
            run_mesh_request_json("["),
            highlight_source_json("not json"),
            run_platform_cli_session_json("{"),
            run_python_notebook_json("bad"),
            run_cap_test_suite_json("{"),
            run_cap_repl_json("{"),
            import_cap_external_json("{"),
            run_mcp_gateway_json("{"),
            run_event_mesh_pipeline_json("{"),
        ] {
            let parsed: Value =
                serde_json::from_str(&raw).expect("error response must be valid JSON");
            assert_eq!(parsed["ok"], false);
            assert!(parsed["error"].as_str().is_some_and(|s| !s.is_empty()));
        }
    }

    #[test]
    fn v02_all_14_starters_and_all_7_new_json_facades_work_end_to_end() {
        let starters = starters::get_starter_templates();
        assert_eq!(starters.len(), 14, "expected 14 total starter templates");

        // 1. cap-ai-orchestration -> runCapTestSuiteJson + runCapReplJson + runMcpGatewayJson
        let ai_cap = starters
            .iter()
            .find(|s| s.id == "cap-ai-orchestration")
            .expect("cap-ai-orchestration starter");
        let suite: Value = serde_json::from_str(&run_cap_test_suite_json(
            &json!({ "files": ai_cap.files, "testFile": "test/service.test.js" }).to_string(),
        ))
        .unwrap();
        assert_eq!(
            suite["ok"], true,
            "cap-ai-orchestration tests failed: {suite}"
        );
        assert_eq!(suite["total"], 2);
        assert_eq!(suite["passed"], 2);
        assert_eq!(suite["failed"], 0);

        let repl: Value = serde_json::from_str(&run_cap_repl_json(
            &json!({
                "files": ai_cap.files,
                "history": ["const { KnowledgeDocs } = cds.entities;"],
                "line": "(await SELECT.from(KnowledgeDocs)).length"
            })
            .to_string(),
        ))
        .unwrap();
        assert_eq!(repl["ok"], true, "repl failed: {repl}");
        assert_eq!(repl["value"], 3);
        assert!(repl["output"].is_string());

        let gw_list: Value = serde_json::from_str(&run_mcp_gateway_json(
            &json!({ "files": ai_cap.files, "method": "tools/list" }).to_string(),
        ))
        .unwrap();
        assert_eq!(gw_list["ok"], true);
        assert!(gw_list["tools"].as_array().unwrap().len() >= 4);

        let gw_call: Value = serde_json::from_str(&run_mcp_gateway_json(
            &json!({
                "files": ai_cap.files,
                "method": "tools/call",
                "toolName": "semanticSearch",
                "arguments": { "query": "hana vector cosine similarity" },
                "persona": "developer"
            })
            .to_string(),
        ))
        .unwrap();
        assert_eq!(gw_call["ok"], true, "gw_call failed: {gw_call}");
        assert_eq!(gw_call["result"]["status"], 200);

        // 2. cap-fiori-elements -> compileCapCdsJson + runCapWorkspaceJson
        let fiori = starters
            .iter()
            .find(|s| s.id == "cap-fiori-elements")
            .expect("cap-fiori-elements starter");
        let fiori_run: Value = serde_json::from_str(&run_cap_workspace_json(
            &json!({
                "files": fiori.files,
                "method": "GET",
                "path": "/odata/v4/fiori-catalog/BookInventory?$orderby=inventoryValue desc"
            })
            .to_string(),
        ))
        .unwrap();
        assert_eq!(fiori_run["ok"], true, "fiori starter failed: {fiori_run}");
        assert_eq!(fiori_run["response"]["status"], 200);
        assert!(
            fiori_run["csn"]["definitions"]["FioriCatalogService.Books"]["@UI.HeaderInfo"]
                .is_object()
        );

        // 3. importCapExternalJson
        let imp: Value = serde_json::from_str(&import_cap_external_json(
            &json!({
                "fileName": "partner.json",
                "content": r#"{"openapi":"3.0.3","info":{"title":"Partner API"},"components":{"schemas":{"Partner":{"type":"object","required":["id"],"properties":{"id":{"type":"string","format":"uuid"},"name":{"type":"string"}}}}}}"#
            })
            .to_string(),
        ))
        .unwrap();
        assert_eq!(imp["ok"], true, "import failed: {imp}");
        assert_eq!(imp["entities"], json!(["Partner"]));
        assert!(
            imp["cdsContent"]
                .as_str()
                .unwrap()
                .contains("entity Partner")
        );

        // 4. All 3 new Python Jupyter notebook starters via runPythonNotebookJson
        for starter_id in [
            "python-hana-knowledge-graph",
            "python-code-based-agents",
            "python-hana-ml-eda",
        ] {
            let nb_starter = starters
                .iter()
                .find(|s| s.id == starter_id)
                .unwrap_or_else(|| panic!("missing starter {starter_id}"));
            let nb_res: Value = serde_json::from_str(&run_python_notebook_json(
                &json!({ "files": nb_starter.files }).to_string(),
            ))
            .unwrap();
            assert_eq!(
                nb_res["ok"], true,
                "notebook starter '{starter_id}' failed: {nb_res}"
            );
            assert!(nb_res["totalFuelUsed"].as_u64().unwrap() > 0);
        }

        // 5. platform-cli-cis-kyma -> runPlatformCliSessionJson with Tab completion
        let cli_starter = starters
            .iter()
            .find(|s| s.id == "platform-cli-cis-kyma")
            .expect("platform-cli-cis-kyma starter");
        let cli_res: Value = serde_json::from_str(&run_platform_cli_session_json(
            &json!({
                "files": cli_starter.files,
                "command": cli_starter.default_command,
                "completePrefix": "kubectl apply -f ky"
            })
            .to_string(),
        ))
        .unwrap();
        assert_eq!(cli_res["ok"], true, "cli starter failed: {cli_res}");
        assert!(
            cli_res["completions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == "kubectl apply -f kyma-agent.yaml")
        );
        assert!(!cli_res["events"].as_array().unwrap().is_empty());

        // 6. runEventMeshPipelineJson
        let ev_res: Value = serde_json::from_str(&run_event_mesh_pipeline_json(
            &json!({
                "files": [{
                    "name": "subscriber.py",
                    "content": "import json, os\nfrom hdbcli import dbapi\nfrom gen_ai_hub.proxy.native.openai import embeddings\ne = json.loads(os.getenv('EVENT_JSON', '{}'))\nd = e.get('data', {})\nv = embeddings.create(input=d['title'] + ' ' + d['content']).data[0].embedding\nwith dbapi.connect() as c:\n    cur = c.cursor()\n    cur.execute('INSERT INTO SAP_DOCS_VECTORS (ID, TITLE, CONTENT, EMBEDDING) VALUES (?, ?, ?, ?)', (101, d['title'], d['content'], json.dumps(v)))\nprint('OK', d['title'])\n"
                }],
                "event": {
                    "topic": "sap/s4/order/created",
                    "data": {
                        "title": "Event Mesh Destination Connector Guide",
                        "content": "Realtime event mesh destination connector onpremise integration api pipeline."
                    }
                },
                "queryAfter": "event mesh destination connector onpremise integration api"
            })
            .to_string(),
        ))
        .unwrap();
        assert_eq!(ev_res["ok"], true, "event mesh pipeline failed: {ev_res}");
        assert_eq!(
            ev_res["ragResult"]["topDocuments"][0]["title"],
            "Event Mesh Destination Connector Guide"
        );
    }
}
