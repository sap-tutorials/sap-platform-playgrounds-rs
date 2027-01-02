//! Virtual **SAP Business AI Platform Mesh** — pure-Rust, zero-OS, WebAssembly-ready
//! cross-runtime request router and hop tracer connecting:
//! - OAuth 2.0 service on SAP platform (`xs-security.json` JWT minting & scope verification)
//! - Application Router (`xs-app.json` route matching, regex capture rewriting, 401/403/404)
//! - Destination service on SAP platform & Cloud Connector (`destinations.json`, `OnPremise`)
//! - CAP Node.js Runtime (`sap-cap-playground`, supporting nested `cds.connect.to(...)`)
//! - Python SAP AI & HANA Runtime (`sap-python-playground`, supporting nested `requests.*`)
//! - ABAP Cloud RAP OData V4 (`/DMO/FLIGHT`, `/DMO/CARRIER`, `/DMO/TRAVEL`)

#![forbid(unsafe_code)]

use sap_cap_playground::{
    ActionKind, CdsAction, CdsEntity, CdsField, CdsModel, CdsParam, CdsService,
    compile_cap_workspace, run_cap_request,
};
use sap_platform_sim::{
    DestinationEntry, PlatformTopology, SimulatedJwt, default_topology,
    evaluate_route_with_topology, event_broker::default_event_broker, merge_workspace_destinations,
    mint_simulated_jwt, parse_and_analyze_mta, parse_and_validate_xs_app,
    parse_and_validate_xs_security, resolve_destination, simulate_mta_deploy,
};
use sap_playground_core::diagnostics::ConsoleBuffer;
use sap_playground_core::{
    CloudEvent, ConsoleEntry, ConsoleLevel, DiagnosticSeverity, MeshTrace, NotebookCellInput,
    NotebookCellKind, PlaygroundDiagnostic, RuntimeContext, SeedTable, VirtualHttpRequest,
    VirtualHttpResponse, VirtualMeshHandler, WorkspaceFile, dmo_seed_tables, topic_matches,
    validate_workspace,
};
use sap_python_playground::{run_python_notebook, run_python_workspace};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum nested cross-runtime hop depth inside the Virtual SAP Business AI Platform Mesh
/// to deterministically prevent routing cycles.
pub const MAX_MESH_DEPTH: usize = 6;

/// Complete result of executing an HTTP request through the Virtual SAP Business AI Platform Mesh.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeshRunResult {
    pub ok: bool,
    pub response: VirtualHttpResponse,
    pub trace: MeshTrace,
    pub console: Vec<ConsoleEntry>,
    pub diagnostics: Vec<PlaygroundDiagnostic>,
    pub vcap_services: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jwt: Option<serde_json::Value>,
    pub fuel_used: u64,
}

fn default_event_type() -> String {
    "com.sap.platform.event.v1".to_owned()
}

/// Inbound CloudEvent payload for the Active Event Mesh real-time grounding pipeline.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventPipelineInput {
    pub topic: String,
    #[serde(default = "default_event_type")]
    pub event_type: String,
    #[serde(default)]
    pub source: Option<String>,
    pub data: serde_json::Value,
}

/// Execution record for a single subscriber matched by the Active Event Mesh broker.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriberExecution {
    pub name: String,
    pub runtime: String,
    pub topic_pattern: String,
    pub status: u16,
    pub console: Vec<ConsoleEntry>,
    pub detail: String,
}

/// Complete result of running an event through SAP Integration Suite, advanced event mesh
/// and optional stateful SAP HANA Cloud Vector Engine RAG verification.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventMeshPipelineResult {
    pub ok: bool,
    pub event: CloudEvent,
    pub matched_subscribers: Vec<SubscriberExecution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rag_result: Option<serde_json::Value>,
    pub trace: MeshTrace,
    pub diagnostics: Vec<PlaygroundDiagnostic>,
}

/// Model Context Protocol (MCP) tool definition synthesized from a CAP CDS OData V4 service.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpGatewayTool {
    pub name: String,
    pub description: String,
    pub service_name: String,
    pub service_path: String,
    pub http_method: String,
    pub path_template: String,
    pub input_schema: serde_json::Value,
}

/// Result returned by [`run_mcp_gateway`] for `tools/list` or `tools/call`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpGatewayResult {
    pub ok: bool,
    pub method: String,
    pub tools: Vec<McpGatewayTool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    pub trace: MeshTrace,
    pub diagnostics: Vec<PlaygroundDiagnostic>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetRuntime {
    Abap,
    Python,
    Cap,
    Unknown,
}

/// Executes an end-to-end request across the Virtual SAP Business AI Platform Mesh:
/// OAuth 2.0 / XSUAA → AppRouter (`xs-app.json`) → Destination Service / Cloud Connector →
/// CAP Node.js / Python SAP AI & HANA / ABAP Cloud RAP OData V4 (with nested multi-hop support).
pub fn run_mesh_request(
    files: &[WorkspaceFile],
    req: VirtualHttpRequest,
    persona: Option<&str>,
    ctx: &RuntimeContext,
) -> MeshRunResult {
    let mut topology = default_topology();
    topology.target.user = ctx.effective_user().to_owned();
    let mut console = ConsoleBuffer::default();
    let mut diagnostics = Vec::new();
    let mut trace = MeshTrace::default();
    let mut fuel_used = 0u64;

    // 1. Validate workspace ceilings
    if let Err(err) = validate_workspace(files) {
        let msg = err.to_string();
        console.push(ConsoleLevel::Error, &msg);
        diagnostics.push(PlaygroundDiagnostic {
            code: "SANDBOX001".to_owned(),
            severity: DiagnosticSeverity::Error,
            message: msg.clone(),
            file: "workspace".to_owned(),
            line: 1,
            column: 1,
            end_line: None,
            end_column: None,
            quick_fix: None,
        });
        let vcap_services = topology.generate_vcap_services(None);
        return MeshRunResult {
            ok: false,
            response: VirtualHttpResponse::error(400, "SANDBOX_LIMIT", msg),
            trace,
            console: console.into_entries(),
            diagnostics,
            vcap_services,
            jwt: None,
            fuel_used: 0,
        };
    }

    // 2. Hydrate PlatformTopology from workspace descriptors
    merge_workspace_destinations(files, &mut topology, &mut diagnostics);

    if let Some(mta_file) = find_file(files, "mta.yaml").or_else(|| find_file(files, "mta.yml")) {
        let (mta_doc, mta_graph) = parse_and_analyze_mta(&mta_file.name, &mta_file.content);
        diagnostics.extend(mta_graph.diagnostics);
        if let Some(doc) = mta_doc
            && !mta_graph.has_cycle
        {
            simulate_mta_deploy(&mut topology, &doc, &mut console);
            register_mta_destinations(&doc, &mut topology);
        }
    }

    // Ensure local CAP workspace service destination `srv-api` resolves automatically
    // when CAP `.cds` files are present (even if `destinations.json` / `mta.yaml` omit it).
    if files
        .iter()
        .any(|f| f.name.to_ascii_lowercase().ends_with(".cds"))
        && !topology
            .destinations
            .iter()
            .any(|d| d.name.eq_ignore_ascii_case("srv-api"))
    {
        let region = topology
            .active_subaccount()
            .map(|s| s.region.clone())
            .unwrap_or_else(|| "eu10".to_owned());
        let subdomain = topology
            .active_subaccount()
            .map(|s| s.subdomain.clone())
            .unwrap_or_else(|| "dev-sandbox-eu10".to_owned());
        topology.destinations.push(DestinationEntry {
            name: "srv-api".to_owned(),
            url: format!("https://{subdomain}-srv.cfapps.{region}.hana.ondemand.com"),
            destination_type: "HTTP".to_owned(),
            proxy_type: "Internet".to_owned(),
            authentication: "OAuth2UserTokenExchange".to_owned(),
            description: Some(
                "Local CAP Node.js OData V4 service on Cloud Foundry runtime on SAP platform"
                    .to_owned(),
            ),
            cloud_connector_location_id: None,
            properties: BTreeMap::new(),
        });
    }

    let xs_security_doc = find_file(files, "xs-security.json").and_then(|file| {
        let (doc, diags) = parse_and_validate_xs_security(&file.name, &file.content);
        diagnostics.extend(diags);
        doc
    });

    let xs_app_doc = find_file(files, "xs-app.json").and_then(|file| {
        let (doc, diags) =
            parse_and_validate_xs_app(&file.name, &file.content, &topology.destinations);
        diagnostics.extend(diags);
        doc
    });

    let vcap_services = topology.generate_vcap_services(None);

    // Determine effective persona & mint simulated OAuth 2.0 JWT
    let effective_persona = resolve_effective_persona(persona, &req, ctx);
    let effective_user = if effective_persona.eq_ignore_ascii_case("anonymous") {
        None
    } else {
        req.user.as_deref().or(ctx.user.as_deref())
    };

    let mut merged_roles = ctx.roles.clone();
    for r in &req.roles {
        if !merged_roles.contains(r) {
            merged_roles.push(r.clone());
        }
    }
    let mut merged_scopes = ctx.scopes.clone();
    for s in &req.scopes {
        if !merged_scopes.contains(s) {
            merged_scopes.push(s.clone());
        }
    }

    let simulated_jwt = mint_simulated_jwt(
        xs_security_doc.as_ref(),
        &effective_persona,
        effective_user,
        &merged_roles,
        &merged_scopes,
    );
    let jwt_json = serde_json::to_value(&simulated_jwt).ok();

    // Hop 1: OAuth 2.0 service on SAP platform (XSUAA)
    let xsuaa_detail = if simulated_jwt.anonymous {
        "Caller persona is 'anonymous' (unauthenticated — no OAuth 2.0 scopes granted).".to_owned()
    } else {
        format!(
            "Minted simulated JWT for persona '{}' ({}) with {} scope(s): [{}].",
            simulated_jwt.persona,
            simulated_jwt.user,
            simulated_jwt.scopes.len(),
            simulated_jwt.scopes.join(", ")
        )
    };
    trace.record(
        "OAuth 2.0 service on SAP platform (XSUAA)",
        "platform",
        if simulated_jwt.anonymous {
            "anonymous_caller"
        } else {
            "mint_jwt"
        },
        simulated_jwt.xsappname.clone(),
        200,
        xsuaa_detail,
        Some(json!({
            "persona": simulated_jwt.persona,
            "user": simulated_jwt.user,
            "anonymous": simulated_jwt.anonymous,
            "scopes": simulated_jwt.scopes,
            "roleTemplates": simulated_jwt.role_templates,
        })),
    );

    let downstream_ctx = build_downstream_context(ctx, &simulated_jwt, &merged_roles);

    let method = normalize_method(&req.method);
    let (clean_path, merged_query) = split_path_and_query(&req.path, &req.query);

    // 2b. A2A Agent Discovery (/.well-known/agent.json)
    if clean_path
        .trim_end_matches('/')
        .to_ascii_lowercase()
        .ends_with("/.well-known/agent.json")
    {
        let (card, source_kind) = resolve_a2a_agent_card(
            files,
            &clean_path,
            &downstream_ctx,
            &vcap_services,
            &mut console,
            &mut diagnostics,
            &mut fuel_used,
        );
        let agent_name = card
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("SAP Business AI Platform Agent")
            .to_owned();
        let skill_count = card
            .get("skills")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);

        trace.record(
            "A2A Agent Discovery",
            "mesh",
            format!("{method} {clean_path}"),
            "/.well-known/agent.json",
            200,
            format!(
                "Resolved A2A AgentCard '{agent_name}' ({skill_count} skill(s), source={source_kind}) on SAP Business AI Platform."
            ),
            Some(json!({
                "agentName": agent_name,
                "skillCount": skill_count,
                "source": source_kind,
                "wellKnownPath": "/.well-known/agent.json",
            })),
        );

        return MeshRunResult {
            ok: true,
            response: VirtualHttpResponse::json_ok(card),
            trace,
            console: console.into_entries(),
            diagnostics,
            vcap_services,
            jwt: jwt_json,
            fuel_used,
        };
    }

    // 3. Evaluate xs-app.json AppRouter route if present
    let mut dispatch_dest = String::new();
    let mut dispatch_path = reconstruct_path(&clean_path, &merged_query);
    let mut dest_already_resolved = false;

    if let Some(ref app_doc) = xs_app_doc {
        let eval = evaluate_route_with_topology(
            app_doc,
            &method,
            &clean_path,
            Some(&simulated_jwt),
            &topology,
        );

        let approuter_target = eval
            .rewritten_target
            .clone()
            .unwrap_or_else(|| clean_path.clone());
        let approuter_detail = eval
            .trace
            .last()
            .cloned()
            .unwrap_or_else(|| eval.decision.clone());

        // Hop 2: AppRouter (xs-app.json)
        trace.record(
            "AppRouter (xs-app.json)",
            "platform",
            format!("{method} {clean_path}"),
            approuter_target.clone(),
            eval.status,
            approuter_detail.clone(),
            Some(json!({
                "decision": eval.decision,
                "matchedRouteIndex": eval.matched_route_index,
                "destination": eval.destination_name,
                "localDir": eval.local_dir,
                "service": eval.service,
                "authenticationType": eval.authentication_type,
                "requiredScopes": eval.required_scopes,
                "missingScopes": eval.missing_scopes,
            })),
        );

        // Logout 302 Redirect
        if eval.status == 302 {
            let mut resp = VirtualHttpResponse::json(
                302,
                json!({
                    "status": 302,
                    "decision": eval.decision,
                    "location": approuter_target,
                }),
            );
            resp.headers
                .insert("location".to_owned(), approuter_target.clone());
            return MeshRunResult {
                ok: true,
                response: resp,
                trace,
                console: console.into_entries(),
                diagnostics,
                vcap_services,
                jwt: jwt_json,
                fuel_used,
            };
        }

        if eval.status != 200 {
            let err_code = match eval.status {
                401 => "APPROUTER_UNAUTHORIZED",
                403 => "APPROUTER_FORBIDDEN",
                404 => "APPROUTER_NOT_FOUND",
                502 => "APPROUTER_DESTINATION_NOT_FOUND",
                _ => "APPROUTER_ERROR",
            };
            let err_msg = format!(
                "AppRouter rejected request: {} — {approuter_detail}",
                eval.decision
            );
            console.push(ConsoleLevel::Warn, &err_msg);
            return MeshRunResult {
                ok: false,
                response: VirtualHttpResponse::error(eval.status, err_code, err_msg),
                trace,
                console: console.into_entries(),
                diagnostics,
                vcap_services,
                jwt: jwt_json,
                fuel_used,
            };
        }

        // Built-in AppRouter User API service (`sap-approuter-userapi`)
        if eval
            .service
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("sap-approuter-userapi"))
        {
            let norm_user_path = normalize_leading_slash(&approuter_target)
                .trim_end_matches('/')
                .to_ascii_lowercase();
            let is_supported_userapi = matches!(
                norm_user_path.as_str(),
                "" | "/attributes"
                    | "/currentuser"
                    | "/user-api/attributes"
                    | "/user-api/currentuser"
            );
            let resp = if is_supported_userapi {
                let payload = build_approuter_userapi_json(&simulated_jwt);
                trace.record(
                    "AppRouter User API (sap-approuter-userapi)",
                    "platform",
                    format!("{method} {approuter_target}"),
                    "sap-approuter-userapi",
                    200,
                    format!(
                        "Served authenticated user attributes for '{}' ({} scope(s)) via built-in sap-approuter-userapi service.",
                        simulated_jwt.user,
                        simulated_jwt.scopes.len()
                    ),
                    Some(payload.clone()),
                );
                VirtualHttpResponse::json_ok(payload)
            } else {
                let msg = format!(
                    "Unknown sap-approuter-userapi endpoint '{approuter_target}'. Supported: /attributes, /currentUser."
                );
                trace.record(
                    "AppRouter User API (sap-approuter-userapi)",
                    "platform",
                    format!("{method} {approuter_target}"),
                    "sap-approuter-userapi",
                    404,
                    msg.clone(),
                    None,
                );
                VirtualHttpResponse::error(404, "USERAPI_NOT_FOUND", msg)
            };
            return MeshRunResult {
                ok: resp.status < 400,
                response: resp,
                trace,
                console: console.into_entries(),
                diagnostics,
                vcap_services,
                jwt: jwt_json,
                fuel_used,
            };
        }

        // Static localDir route
        if let Some(ref local_dir) = eval.local_dir {
            let resp = serve_local_dir(files, local_dir, &approuter_target);
            trace.record(
                "Static Content (localDir)",
                "platform",
                format!("{method} {approuter_target}"),
                local_dir.clone(),
                resp.status,
                format!("Served static asset '{approuter_target}' from localDir '{local_dir}'."),
                Some(json!({ "localDir": local_dir, "target": approuter_target })),
            );
            return MeshRunResult {
                ok: resp.status < 400,
                response: resp,
                trace,
                console: console.into_entries(),
                diagnostics,
                vcap_services,
                jwt: jwt_json,
                fuel_used,
            };
        }

        // Destination resolution Hop 3
        if let Some(ref dest_name) = eval.destination_name {
            let resolution = eval
                .resolved_destination
                .unwrap_or_else(|| resolve_destination(&topology, dest_name));
            let is_onprem = resolution
                .proxy_type
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case("OnPremise"));
            let hop_component = if is_onprem {
                "Destination service & Cloud Connector"
            } else {
                "Destination service on SAP platform"
            };
            trace.record(
                hop_component,
                "platform",
                "resolve_destination",
                dest_name.clone(),
                if resolution.found { 200 } else { 502 },
                resolution.auth_strategy_trace.join(" "),
                serde_json::to_value(&resolution).ok(),
            );
            dispatch_dest = dest_name.clone();
            dest_already_resolved = true;
        }

        let normalized_target = normalize_leading_slash(&approuter_target);
        dispatch_path = reconstruct_path(&normalized_target, &merged_query);
    }

    // 4. Dispatch downstream request via internal MeshBus
    let mut forwarded = VirtualHttpRequest {
        method,
        path: dispatch_path,
        headers: req.headers,
        query: merged_query,
        body: req.body,
        user: downstream_ctx.user.clone(),
        roles: downstream_ctx.roles.clone(),
        scopes: downstream_ctx.scopes.clone(),
    };
    if !simulated_jwt.anonymous && !simulated_jwt.token.is_empty() {
        forwarded
            .headers
            .entry("authorization".to_owned())
            .or_insert_with(|| format!("Bearer {}", simulated_jwt.token));
    }

    let mut bus = MeshBus {
        files,
        topology: &topology,
        vcap_services: &vcap_services,
        ctx: &downstream_ctx,
        trace: &mut trace,
        console: &mut console,
        diagnostics: &mut diagnostics,
        fuel_used: &mut fuel_used,
        depth: 0,
    };

    let response = bus.dispatch_internal(&dispatch_dest, forwarded, dest_already_resolved);
    let ok = response.status < 400;

    MeshRunResult {
        ok,
        response,
        trace,
        console: console.into_entries(),
        diagnostics,
        vcap_services,
        jwt: jwt_json,
        fuel_used,
    }
}

struct MeshBus<'a> {
    files: &'a [WorkspaceFile],
    topology: &'a PlatformTopology,
    vcap_services: &'a Value,
    ctx: &'a RuntimeContext,
    trace: &'a mut MeshTrace,
    console: &'a mut ConsoleBuffer,
    diagnostics: &'a mut Vec<PlaygroundDiagnostic>,
    fuel_used: &'a mut u64,
    depth: usize,
}

impl VirtualMeshHandler for MeshBus<'_> {
    fn dispatch(
        &mut self,
        destination_or_url: &str,
        req: VirtualHttpRequest,
    ) -> VirtualHttpResponse {
        self.dispatch_internal(destination_or_url, req, false)
    }
}

impl MeshBus<'_> {
    fn dispatch_internal(
        &mut self,
        destination_or_url: &str,
        req: VirtualHttpRequest,
        dest_already_resolved: bool,
    ) -> VirtualHttpResponse {
        if self.depth >= MAX_MESH_DEPTH {
            let msg = format!(
                "Virtual SAP Business AI Platform Mesh recursion cap ({MAX_MESH_DEPTH} hops) reached while calling '{destination_or_url}' ({}).",
                req.path
            );
            self.trace.record(
                "Virtual SAP Business AI Platform Mesh",
                "mesh",
                "cycle_guard",
                destination_or_url.to_owned(),
                508,
                msg.clone(),
                Some(json!({ "depth": self.depth, "maxDepth": MAX_MESH_DEPTH })),
            );
            return VirtualHttpResponse::error(508, "MESH_DEPTH_EXCEEDED", msg);
        }

        // Resolve named destination on nested or direct calls if not already traced by AppRouter
        let dest_name = extract_destination_name(destination_or_url);
        if !dest_already_resolved
            && let Some(ref dname) = dest_name
            && self
                .topology
                .destinations
                .iter()
                .any(|d| d.name.eq_ignore_ascii_case(dname))
        {
            let resolution = resolve_destination(self.topology, dname);
            let is_onprem = resolution
                .proxy_type
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case("OnPremise"));
            let hop_component = if is_onprem {
                "Destination service & Cloud Connector"
            } else {
                "Destination service on SAP platform"
            };
            self.trace.record(
                hop_component,
                "platform",
                "resolve_destination",
                dname.clone(),
                if resolution.found { 200 } else { 502 },
                resolution.auth_strategy_trace.join(" "),
                serde_json::to_value(&resolution).ok(),
            );
        }

        let target = classify_target(destination_or_url, &req.path, self.files);
        match target {
            TargetRuntime::Cap => self.dispatch_cap(destination_or_url, req),
            TargetRuntime::Python => self.dispatch_python(destination_or_url, req),
            TargetRuntime::Abap => self.dispatch_abap_dmo(destination_or_url, req),
            TargetRuntime::Unknown => {
                let msg = format!(
                    "No downstream runtime matched destination '{destination_or_url}' and path '{}'. Add .cds, .py, or target /DMO/FLIGHT.",
                    req.path
                );
                self.trace.record(
                    "Virtual SAP Business AI Platform Mesh",
                    "mesh",
                    format!("{} {}", req.method, req.path),
                    destination_or_url.to_owned(),
                    404,
                    msg.clone(),
                    None,
                );
                VirtualHttpResponse::error(404, "MESH_NO_TARGET", msg)
            }
        }
    }

    fn dispatch_cap(
        &mut self,
        destination_or_url: &str,
        req: VirtualHttpRequest,
    ) -> VirtualHttpResponse {
        let action = format!("{} {}", normalize_method(&req.method), req.path);
        self.trace.record(
            "CAP Node.js Runtime",
            "cap",
            action.clone(),
            req.path.clone(),
            200,
            format!("Dispatching {action} to CAP OData V4 service runtime."),
            Some(json!({ "destination": destination_or_url, "depth": self.depth })),
        );
        let hop_idx = self.trace.hops.len() - 1;

        let cap_res = {
            let mut child = MeshBus {
                files: self.files,
                topology: self.topology,
                vcap_services: self.vcap_services,
                ctx: self.ctx,
                trace: self.trace,
                console: self.console,
                diagnostics: self.diagnostics,
                fuel_used: self.fuel_used,
                depth: self.depth + 1,
            };
            run_cap_request(self.files, req, self.ctx, Some(&mut child))
        };

        *self.fuel_used = self.fuel_used.saturating_add(cap_res.fuel_used);
        for entry in cap_res.console {
            self.console
                .push_with_data(entry.level, entry.text, entry.data);
        }
        for diag in cap_res.diagnostics {
            if !self.diagnostics.contains(&diag) {
                self.diagnostics.push(diag);
            }
        }

        if let Some(hop) = self.trace.hops.get_mut(hop_idx) {
            hop.status = cap_res.response.status;
            hop.detail = format!(
                "CAP Node.js handled {action} -> HTTP {} ({} VM steps).",
                cap_res.response.status, cap_res.fuel_used
            );
            hop.metadata = Some(json!({
                "destination": destination_or_url,
                "depth": self.depth,
                "fuelUsed": cap_res.fuel_used,
            }));
        }

        cap_res.response
    }

    fn dispatch_python(
        &mut self,
        destination_or_url: &str,
        req: VirtualHttpRequest,
    ) -> VirtualHttpResponse {
        let action = format!("{} {}", normalize_method(&req.method), req.path);
        self.trace.record(
            "Python SAP AI & HANA Runtime",
            "python",
            action.clone(),
            req.path.clone(),
            200,
            format!("Dispatching {action} to Python SAP AI & HANA microservice."),
            Some(json!({ "destination": destination_or_url, "depth": self.depth })),
        );
        let hop_idx = self.trace.hops.len() - 1;

        let mut py_ctx = self.ctx.clone();
        let req_payload = json!({
            "method": req.method,
            "path": req.path,
            "headers": req.headers,
            "query": req.query,
            "body": req.body,
            "user": req.user,
            "roles": req.roles,
            "scopes": req.scopes,
        });
        py_ctx.env.insert(
            "MESH_REQUEST_JSON".to_owned(),
            serde_json::to_string(&req_payload).unwrap_or_else(|_| "{}".to_owned()),
        );
        py_ctx.env.insert(
            "VCAP_SERVICES".to_owned(),
            serde_json::to_string(self.vcap_services).unwrap_or_else(|_| "{}".to_owned()),
        );

        let py_res = {
            let mut child = MeshBus {
                files: self.files,
                topology: self.topology,
                vcap_services: self.vcap_services,
                ctx: self.ctx,
                trace: self.trace,
                console: self.console,
                diagnostics: self.diagnostics,
                fuel_used: self.fuel_used,
                depth: self.depth + 1,
            };
            run_python_workspace(
                self.files,
                None,
                &py_ctx,
                Some(self.vcap_services),
                Some(&mut child),
            )
        };

        *self.fuel_used = self.fuel_used.saturating_add(py_res.fuel_used);
        let mut output_lines = Vec::new();
        for entry in py_res.console {
            if entry.level != ConsoleLevel::Error {
                output_lines.push(entry.text.clone());
            }
            self.console
                .push_with_data(entry.level, entry.text, entry.data);
        }
        for diag in py_res.diagnostics {
            if !self.diagnostics.contains(&diag) {
                self.diagnostics.push(diag);
            }
        }

        let response = if !py_res.ok {
            let err_msg = py_res
                .error
                .unwrap_or_else(|| "Python runtime execution failed".to_owned());
            VirtualHttpResponse::error(500, "PYTHON_RUNTIME_ERROR", err_msg)
        } else if let Some(parsed_json) = extract_json_from_lines(&output_lines) {
            VirtualHttpResponse::json_ok(parsed_json)
        } else {
            VirtualHttpResponse::json_ok(json!({
                "ok": true,
                "output": output_lines,
            }))
        };

        if let Some(hop) = self.trace.hops.get_mut(hop_idx) {
            hop.status = response.status;
            hop.detail = format!(
                "Python SAP AI & HANA Runtime handled {action} -> HTTP {} ({} VM steps).",
                response.status, py_res.fuel_used
            );
            hop.metadata = Some(json!({
                "destination": destination_or_url,
                "depth": self.depth,
                "fuelUsed": py_res.fuel_used,
            }));
        }

        response
    }

    fn dispatch_abap_dmo(
        &mut self,
        destination_or_url: &str,
        req: VirtualHttpRequest,
    ) -> VirtualHttpResponse {
        let method = normalize_method(&req.method);
        let (clean_path, query) = split_path_and_query(&req.path, &req.query);
        let tables = dmo_seed_tables();

        let (table, entity_set) = select_dmo_table(&tables, &clean_path);
        let key_filter = extract_odata_key_predicate(&clean_path);

        let mut rows: Vec<BTreeMap<String, Value>> = table.rows.clone();

        if let Some(ref key_val) = key_filter {
            let first_col = table.columns.first().cloned().unwrap_or_default();
            rows.retain(|r| {
                r.get(&first_col)
                    .and_then(value_as_plain_string)
                    .is_some_and(|v| v.eq_ignore_ascii_case(key_val))
            });
        }

        if let Some(filter_expr) = query.get("$filter") {
            rows.retain(|row| eval_simple_odata_filter(row, filter_expr));
        }

        let total_count = rows.len();

        if let Some(skip_val) = query.get("$skip").and_then(|s| s.parse::<usize>().ok()) {
            rows = rows.into_iter().skip(skip_val).collect();
        }
        if let Some(top_val) = query.get("$top").and_then(|s| s.parse::<usize>().ok()) {
            rows.truncate(top_val);
        }

        if let Some(select_cols) = query.get("$select") {
            let wanted: Vec<String> = select_cols
                .split(',')
                .map(|c| c.trim().to_ascii_uppercase())
                .filter(|c| !c.is_empty())
                .collect();
            if !wanted.is_empty() {
                for row in &mut rows {
                    row.retain(|k, _| wanted.contains(&k.to_ascii_uppercase()));
                }
            }
        }

        let response = if key_filter.is_some() {
            if let Some(first) = rows.first() {
                let mut obj = Map::new();
                obj.insert(
                    "@odata.context".to_owned(),
                    json!(format!("$metadata#{entity_set}/$entity")),
                );
                for (k, v) in first {
                    obj.insert(k.clone(), v.clone());
                }
                VirtualHttpResponse::json_ok(Value::Object(obj))
            } else {
                VirtualHttpResponse::error(
                    404,
                    "ABAP_ENTITY_NOT_FOUND",
                    format!("No entity found in {} for path '{}'.", table.name, req.path),
                )
            }
        } else {
            let mut payload = Map::new();
            payload.insert(
                "@odata.context".to_owned(),
                json!(format!("$metadata#{entity_set}")),
            );
            if query
                .get("$count")
                .is_some_and(|v| v.eq_ignore_ascii_case("true"))
            {
                payload.insert("@odata.count".to_owned(), json!(total_count));
            }
            payload.insert("value".to_owned(), json!(rows));
            VirtualHttpResponse::json_ok(Value::Object(payload))
        };

        let dest_label = if destination_or_url.trim().is_empty() {
            "abap-flight-rap"
        } else {
            destination_or_url
        };
        self.trace.record(
            "ABAP Cloud RAP OData V4",
            "abap",
            format!("{method} {}", req.path),
            table.name.clone(),
            response.status,
            format!(
                "Served {} row(s) from ABAP Cloud {} via destination '{dest_label}'.",
                rows.len(),
                table.name
            ),
            Some(json!({
                "destination": dest_label,
                "entity": table.name,
                "rowCount": rows.len(),
                "depth": self.depth,
            })),
        );

        response
    }
}

fn normalize_leading_slash(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        "/".to_owned()
    } else if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("/{trimmed}")
    }
}

fn capitalize_word(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => {
            let mut out = first.to_uppercase().to_string();
            out.push_str(&chars.as_str().to_ascii_lowercase());
            out
        }
        None => String::new(),
    }
}

fn build_approuter_userapi_json(jwt: &SimulatedJwt) -> Value {
    let local_part = jwt.user.split('@').next().unwrap_or(&jwt.persona);
    let mut name_parts = local_part
        .split(['.', '_', '-'])
        .filter(|s| !s.trim().is_empty());
    let firstname = name_parts
        .next()
        .map(capitalize_word)
        .unwrap_or_else(|| capitalize_word(&jwt.persona));
    let lastname = name_parts
        .next()
        .map(capitalize_word)
        .unwrap_or_else(|| "User".to_owned());
    let display_name = format!("{firstname} {lastname} ({})", jwt.user);

    json!({
        "firstname": firstname,
        "lastname": lastname,
        "email": jwt.user,
        "name": jwt.user,
        "displayName": display_name,
        "scopes": jwt.scopes,
        "attributes": {
            "Groups": jwt.role_templates
        }
    })
}

fn find_file<'a>(files: &'a [WorkspaceFile], suffix: &str) -> Option<&'a WorkspaceFile> {
    let target = suffix.to_ascii_lowercase();
    let slash_target = format!("/{target}");
    files.iter().find(|f| {
        let lower = f.name.to_ascii_lowercase();
        lower == target || lower.ends_with(&slash_target)
    })
}

fn register_mta_destinations(doc: &sap_platform_sim::MtaDocument, topology: &mut PlatformTopology) {
    let region = topology
        .active_subaccount()
        .map(|s| s.region.clone())
        .unwrap_or_else(|| "eu10".to_owned());
    let subdomain = topology
        .active_subaccount()
        .map(|s| s.subdomain.clone())
        .unwrap_or_else(|| "dev-sandbox-eu10".to_owned());
    let domain = format!("cfapps.{region}.hana.ondemand.com");

    let mut provides_owner: BTreeMap<String, String> = BTreeMap::new();
    for m in &doc.modules {
        for p in &m.provides {
            provides_owner.insert(p.name.clone(), m.name.clone());
        }
    }

    for module in &doc.modules {
        for req in &module.requires {
            if req.group.as_deref() == Some("destinations") {
                let dest_name = req
                    .properties
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&req.name)
                    .to_owned();
                if topology
                    .destinations
                    .iter()
                    .any(|d| d.name.eq_ignore_ascii_case(&dest_name))
                {
                    continue;
                }
                let provider_mod = provides_owner
                    .get(&req.name)
                    .cloned()
                    .unwrap_or_else(|| req.name.clone());
                let url = format!("https://{subdomain}-{provider_mod}.{domain}");
                topology.destinations.push(DestinationEntry {
                    name: dest_name,
                    url,
                    destination_type: "HTTP".to_owned(),
                    proxy_type: "Internet".to_owned(),
                    authentication: "OAuth2UserTokenExchange".to_owned(),
                    description: Some(format!(
                        "MTA destination bound to module '{provider_mod}' on Cloud Foundry runtime on SAP platform"
                    )),
                    cloud_connector_location_id: None,
                    properties: BTreeMap::new(),
                });
            }
        }
    }
}

fn resolve_effective_persona(
    persona: Option<&str>,
    req: &VirtualHttpRequest,
    ctx: &RuntimeContext,
) -> String {
    if let Some(p) = persona.map(str::trim).filter(|s| !s.is_empty()) {
        return p.to_owned();
    }
    if req
        .user
        .as_deref()
        .or(ctx.user.as_deref())
        .is_some_and(|u| u.eq_ignore_ascii_case("anonymous"))
    {
        return "anonymous".to_owned();
    }
    let all_roles = req.roles.iter().chain(ctx.roles.iter());
    for r in all_roles {
        let lower = r.to_ascii_lowercase();
        if lower.contains("admin") {
            return "admin".to_owned();
        }
    }
    for r in req.roles.iter().chain(ctx.roles.iter()) {
        let lower = r.to_ascii_lowercase();
        if lower.contains("view") {
            return "viewer".to_owned();
        }
    }
    "developer".to_owned()
}

fn build_downstream_context(
    base: &RuntimeContext,
    jwt: &SimulatedJwt,
    merged_roles: &[String],
) -> RuntimeContext {
    if jwt.anonymous {
        return RuntimeContext {
            user: None,
            roles: Vec::new(),
            scopes: Vec::new(),
            tenant: base.tenant.clone(),
            locale: base.locale.clone(),
            date: base.date.clone(),
            env: base.env.clone(),
            max_fuel: base.max_fuel,
        };
    }

    let mut roles_set: BTreeSet<String> = BTreeSet::new();
    for r in merged_roles {
        if !r.trim().is_empty() {
            roles_set.insert(r.clone());
        }
    }
    if !jwt.persona.is_empty() {
        roles_set.insert(jwt.persona.clone());
    }
    for rt in &jwt.role_templates {
        roles_set.insert(rt.clone());
        roles_set.insert(rt.to_ascii_lowercase());
    }
    for sc in &jwt.scopes {
        if let Some((_, short)) = sc.split_once('.') {
            roles_set.insert(short.to_owned());
            roles_set.insert(short.to_ascii_lowercase());
        }
    }
    roles_set.insert("authenticated-user".to_owned());

    RuntimeContext {
        user: Some(jwt.user.clone()),
        roles: roles_set.into_iter().collect(),
        scopes: jwt.scopes.clone(),
        tenant: base.tenant.clone(),
        locale: base.locale.clone(),
        date: base.date.clone(),
        env: base.env.clone(),
        max_fuel: base.max_fuel,
    }
}

fn normalize_method(method: &str) -> String {
    let m = method.trim().to_ascii_uppercase();
    if m.is_empty() { "GET".to_owned() } else { m }
}

fn split_path_and_query(
    raw_path: &str,
    existing_query: &BTreeMap<String, String>,
) -> (String, BTreeMap<String, String>) {
    let mut query = existing_query.clone();
    let clean_path = match raw_path.split_once('?') {
        Some((p, qs)) => {
            for pair in qs.split('&') {
                if pair.is_empty() {
                    continue;
                }
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                query
                    .entry(percent_decode(k))
                    .or_insert_with(|| percent_decode(v));
            }
            p.to_owned()
        }
        None => raw_path.to_owned(),
    };
    (clean_path, query)
}

fn reconstruct_path(clean_path: &str, query: &BTreeMap<String, String>) -> String {
    if query.is_empty() {
        return clean_path.to_owned();
    }
    let qs = query
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    format!("{clean_path}?{qs}")
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
                && let Ok(val) = u8::from_str_radix(hex_str, 16)
            {
                out.push(val);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn extract_destination_name(dest_or_url: &str) -> Option<String> {
    let trimmed = dest_or_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((_, rest)) = trimmed.split_once("://") {
        let host = rest.split('/').next().unwrap_or("");
        let host_no_port = host.split(':').next().unwrap_or("");
        if host_no_port.is_empty() || host_no_port.eq_ignore_ascii_case("mesh") {
            return None;
        }
        return Some(host_no_port.to_owned());
    }
    Some(trimmed.to_owned())
}

fn classify_target(dest_or_url: &str, path: &str, files: &[WorkspaceFile]) -> TargetRuntime {
    let dest_lower = dest_or_url.trim().to_ascii_lowercase();
    let path_lower = path.trim().to_ascii_lowercase();
    let has_cds = files
        .iter()
        .any(|f| f.name.to_ascii_lowercase().ends_with(".cds"));
    let has_py = files
        .iter()
        .any(|f| f.name.to_ascii_lowercase().ends_with(".py"));

    // 1. Explicit ABAP Cloud RAP OData V4 destination or /DMO/ path
    if dest_lower == "abap-flight-rap"
        || dest_lower == "s4-onprem-cloud-connector"
        || dest_lower.contains("abap")
        || dest_lower.contains("s4-onprem")
        || dest_lower.contains("flight")
        || path_lower.contains("/dmo/")
        || path_lower.contains("/flight")
        || path_lower.contains("/travel")
        || path_lower.contains("/carrier")
        || path_lower.contains("zui_flight")
    {
        return TargetRuntime::Abap;
    }

    // 2. Python SAP AI & HANA Runtime
    if dest_lower == "python-ai-svc"
        || dest_lower.contains("python")
        || dest_lower.contains("ai-svc")
        || dest_lower.ends_with("-ai")
        || dest_lower == "ai"
        || (has_py
            && (path_lower.starts_with("/ai/")
                || path_lower == "/ai"
                || path_lower.starts_with("/python/")
                || path_lower == "/python"))
    {
        return TargetRuntime::Python;
    }

    // 3. CAP Node.js Runtime
    if dest_lower == "cap-bookshop"
        || dest_lower.contains("cap")
        || dest_lower.contains("srv")
        || dest_lower.contains("catalog")
        || dest_lower.contains("bookshop")
        || (has_cds
            && (path_lower.starts_with("/odata/v4/")
                || path_lower.starts_with("/odata/")
                || path_lower == "/"))
    {
        return TargetRuntime::Cap;
    }

    // 4. Workspace-based fallback
    if has_cds && path_lower.starts_with("/odata") {
        TargetRuntime::Cap
    } else if has_py && !has_cds {
        TargetRuntime::Python
    } else if has_cds {
        TargetRuntime::Cap
    } else if has_py {
        TargetRuntime::Python
    } else {
        TargetRuntime::Unknown
    }
}

fn serve_local_dir(files: &[WorkspaceFile], local_dir: &str, target: &str) -> VirtualHttpResponse {
    let clean_dir = local_dir.trim_matches('/');
    let clean_target = target.trim_start_matches('/');
    let candidate = if clean_dir.is_empty() {
        clean_target.to_owned()
    } else {
        format!("{clean_dir}/{clean_target}")
    };

    let content_type = if clean_target.ends_with(".html") || clean_target.ends_with(".htm") {
        "text/html; charset=utf-8"
    } else if clean_target.ends_with(".json") {
        "application/json"
    } else if clean_target.ends_with(".js") || clean_target.ends_with(".mjs") {
        "application/javascript; charset=utf-8"
    } else if clean_target.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if clean_target.ends_with(".svg") {
        "image/svg+xml"
    } else {
        "text/plain; charset=utf-8"
    };

    if let Some(found) = files.iter().find(|f| {
        let norm = f.name.trim_start_matches("./").trim_start_matches('/');
        norm.eq_ignore_ascii_case(&candidate) || norm.eq_ignore_ascii_case(clean_target)
    }) {
        return VirtualHttpResponse::text(200, content_type, found.content.clone());
    }

    VirtualHttpResponse::text(
        200,
        content_type,
        format!(
            "<!-- Simulated static resource '{target}' from localDir '{local_dir}' on SAP Business AI Platform AppRouter -->"
        ),
    )
}

fn extract_json_from_lines(lines: &[String]) -> Option<Value> {
    // Prefer the last line that parses as a JSON object or array
    for line in lines.iter().rev() {
        let trimmed = line.trim();
        if ((trimmed.starts_with('{') && trimmed.ends_with('}'))
            || (trimmed.starts_with('[') && trimmed.ends_with(']')))
            && let Ok(val) = serde_json::from_str::<Value>(trimmed)
        {
            return Some(val);
        }
    }
    let joined = lines.join("\n");
    let trimmed = joined.trim();
    if ((trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']')))
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
    {
        return Some(val);
    }
    None
}

fn select_dmo_table<'a>(
    tables: &'a [SeedTable],
    clean_path: &str,
) -> (&'a SeedTable, &'static str) {
    let lower = clean_path.to_ascii_lowercase();
    if lower.contains("carrier")
        && let Some(t) = tables.iter().find(|t| t.name == "/DMO/CARRIER")
    {
        return (t, "Carrier");
    }
    if lower.contains("travel")
        && let Some(t) = tables.iter().find(|t| t.name == "/DMO/TRAVEL")
    {
        return (t, "Travel");
    }
    let flight = tables
        .iter()
        .find(|t| t.name == "/DMO/FLIGHT")
        .unwrap_or(&tables[0]);
    (flight, "Flights")
}

fn extract_odata_key_predicate(clean_path: &str) -> Option<String> {
    let last_seg = clean_path.trim_end_matches('/').rsplit('/').next()?;
    let open = last_seg.find('(')?;
    let close = last_seg.rfind(')')?;
    if close <= open + 1 {
        return None;
    }
    let inner = last_seg[open + 1..close].trim();
    // Handle both `Flights('LH')` and `Flights(CARRIER_ID='LH')`
    let raw_val = match inner.split_once('=') {
        Some((_, rhs)) => rhs.trim(),
        None => inner,
    };
    let unquoted = raw_val
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .unwrap_or(raw_val);
    if unquoted.is_empty() {
        None
    } else {
        Some(unquoted.to_owned())
    }
}

fn eval_simple_odata_filter(row: &BTreeMap<String, Value>, expr: &str) -> bool {
    for clause in split_and_clauses(expr) {
        let trimmed = clause.trim().trim_matches(|c| c == '(' || c == ')').trim();
        if trimmed.is_empty() {
            continue;
        }
        if !eval_single_odata_clause(row, trimmed) {
            return false;
        }
    }
    true
}

fn split_and_clauses(expr: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let tokens: Vec<&str> = expr.split_whitespace().collect();
    for tok in tokens {
        let quote_count = tok.chars().filter(|&c| c == '\'').count();
        if !in_quote && tok.eq_ignore_ascii_case("and") {
            if !cur.trim().is_empty() {
                parts.push(cur.trim().to_owned());
                cur.clear();
            }
            continue;
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(tok);
        if quote_count % 2 == 1 {
            in_quote = !in_quote;
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur.trim().to_owned());
    }
    parts
}

fn eval_single_odata_clause(row: &BTreeMap<String, Value>, clause: &str) -> bool {
    for op in [" eq ", " ne ", " ge ", " le ", " gt ", " lt "] {
        let lower = clause.to_ascii_lowercase();
        if let Some(pos) = lower.find(op) {
            let lhs_field = clause[..pos].trim();
            let rhs_raw = clause[pos + op.len()..].trim();
            let rhs_str = rhs_raw
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
                .unwrap_or(rhs_raw);

            let actual = row
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(lhs_field))
                .map(|(_, v)| v);
            let Some(val) = actual else {
                return false;
            };

            if let (Some(lv), Ok(rv)) = (val.as_f64(), rhs_str.parse::<f64>()) {
                return match op.trim() {
                    "eq" => (lv - rv).abs() < 1e-9,
                    "ne" => (lv - rv).abs() >= 1e-9,
                    "gt" => lv > rv,
                    "ge" => lv >= rv,
                    "lt" => lv < rv,
                    "le" => lv <= rv,
                    _ => true,
                };
            }

            let lv_str = value_as_plain_string(val).unwrap_or_default();
            return match op.trim() {
                "eq" => lv_str.eq_ignore_ascii_case(rhs_str),
                "ne" => !lv_str.eq_ignore_ascii_case(rhs_str),
                "gt" => lv_str.as_str() > rhs_str,
                "ge" => lv_str.as_str() >= rhs_str,
                "lt" => lv_str.as_str() < rhs_str,
                "le" => lv_str.as_str() <= rhs_str,
                _ => true,
            };
        }
    }
    true
}

fn value_as_plain_string(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// A2A Agent Discovery (/.well-known/agent.json)
// ---------------------------------------------------------------------------

fn resolve_a2a_agent_card(
    files: &[WorkspaceFile],
    clean_path: &str,
    ctx: &RuntimeContext,
    vcap_services: &Value,
    console: &mut ConsoleBuffer,
    diagnostics: &mut Vec<PlaygroundDiagnostic>,
    fuel_used: &mut u64,
) -> (Value, &'static str) {
    // 1. Explicit static agent card file in workspace
    if let Some(static_card) =
        find_file(files, ".well-known/agent.json").or_else(|| find_file(files, "agent.json"))
        && let Ok(parsed) = serde_json::from_str::<Value>(&static_card.content)
        && parsed.is_object()
    {
        return (parsed, "static");
    }

    // 2. Python file constructing an A2A AgentCard
    if let Some(py_agent) = files.iter().find(|f| {
        let lower = f.name.to_ascii_lowercase();
        lower.ends_with(".py")
            && (f.content.contains("AgentCard")
                || f.content.contains("to_well_known_json")
                || f.content.contains("from a2a"))
    }) {
        let mut py_ctx = ctx.clone();
        py_ctx.env.insert(
            "MESH_REQUEST_JSON".to_owned(),
            json!({ "method": "GET", "path": clean_path }).to_string(),
        );
        let py_res = run_python_workspace(
            files,
            Some(&py_agent.name),
            &py_ctx,
            Some(vcap_services),
            None,
        );
        *fuel_used = fuel_used.saturating_add(py_res.fuel_used);
        let mut lines = Vec::new();
        for entry in py_res.console {
            if entry.level != ConsoleLevel::Error {
                lines.push(entry.text.clone());
            }
            console.push_with_data(entry.level, entry.text, entry.data);
        }
        for diag in py_res.diagnostics {
            if !diagnostics.contains(&diag) {
                diagnostics.push(diag);
            }
        }
        if py_res.ok
            && let Some(val) = extract_json_from_lines(&lines)
            && val.is_object()
            && val.get("name").is_some()
            && (val.get("skills").is_some()
                || val.get("wellKnownPath").is_some()
                || val.get("url").is_some())
        {
            return (val, "python");
        }
    }

    // 3. Synthesize A2A AgentCard from CAP CDS services and/or Python @tool functions
    let mut skills: Vec<Value> = Vec::new();
    let mut agent_name = "SAP Business AI Platform Mesh Agent".to_owned();
    let mut agent_desc =
        "Agent-to-Agent (A2A) endpoint synthesized on SAP Business AI Platform.".to_owned();

    let has_cds = files
        .iter()
        .any(|f| f.name.to_ascii_lowercase().ends_with(".cds"));
    if has_cds {
        let compiled = compile_cap_workspace(files);
        if let Some(first_svc) = compiled.model.services.values().next() {
            agent_name = format!("{} A2A Agent", first_svc.short_name);
            agent_desc = format!(
                "CAP OData V4 A2A agent for {} on SAP Business AI Platform.",
                first_svc.name
            );
        }
        for svc in compiled.model.services.values() {
            for ent in &svc.entities {
                skills.push(json!({
                    "id": format!("query-{}", ent.short_name.to_ascii_lowercase()),
                    "name": format!("Query {}", ent.short_name),
                    "description": format!(
                        "Read and filter {} records via {} ({})",
                        ent.short_name, svc.short_name, svc.path
                    ),
                    "tags": ["cap", "odata-v4", ent.short_name.to_ascii_lowercase()],
                }));
            }
            for act in &svc.actions {
                skills.push(json!({
                    "id": format!("invoke-{}", act.name.to_ascii_lowercase()),
                    "name": act.name,
                    "description": format!(
                        "Invoke CAP {} '{}' on {}",
                        if act.kind == ActionKind::Action { "action" } else { "function" },
                        act.name,
                        svc.short_name
                    ),
                    "tags": ["cap", "odata-v4", act.name.to_ascii_lowercase()],
                }));
            }
        }
    }

    for f in files {
        if !f.name.to_ascii_lowercase().ends_with(".py") {
            continue;
        }
        let py_lines: Vec<&str> = f.content.lines().collect();
        for idx in 0..py_lines.len() {
            if py_lines[idx].trim_start().starts_with("@tool")
                && let Some(next_line) = py_lines.get(idx + 1)
                && let Some(after_def) = next_line.trim_start().strip_prefix("def ")
                && let Some(fn_name) = after_def.split('(').next().map(str::trim)
                && !fn_name.is_empty()
            {
                skills.push(json!({
                    "id": fn_name.replace('_', "-"),
                    "name": fn_name,
                    "description": format!("Python agent tool '{}' from {}", fn_name, f.name),
                    "tags": ["python", "agent-tool"],
                }));
            }
        }
    }

    if skills.is_empty() {
        skills.push(json!({
            "id": "sap-platform-query",
            "name": "SAP Business AI Platform Mesh Query",
            "description": "Invoke services routed across the Virtual SAP Business AI Platform Mesh.",
            "tags": ["sap", "mesh"],
        }));
    }

    let card = json!({
        "name": agent_name,
        "description": agent_desc,
        "url": "https://agent.sandbox.sap.internal/a2a",
        "version": "1.0.0",
        "protocolVersion": "0.2.0",
        "wellKnownPath": "/.well-known/agent.json",
        "provider": {
            "organization": "SAP Business AI Platform",
            "url": "https://developers.sap.com"
        },
        "capabilities": {
            "streaming": false,
            "pushNotifications": false,
            "stateTransitionHistory": true
        },
        "defaultInputModes": ["application/json", "text/plain"],
        "defaultOutputModes": ["application/json", "text/plain"],
        "skills": skills,
    });

    (card, "synthesized")
}

// ---------------------------------------------------------------------------
// Active Event Mesh Real-Time Grounding Pipeline
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct CustomEventSubscription {
    queue: String,
    pattern: String,
    file: Option<String>,
    runtime: Option<String>,
}

/// Publishes a CloudEvent v1.0 through the **SAP Integration Suite, advanced event mesh**
/// broker, executes matching workspace subscribers (passing `EVENT_JSON` into Python
/// subscriber `ctx.env`), and optionally runs a follow-up RAG query in the SAME stateful
/// SAP HANA Cloud Vector Engine database via a 2-cell Python notebook!
pub fn run_event_mesh_pipeline(
    files: &[WorkspaceFile],
    input: EventPipelineInput,
    query_after: Option<&str>,
    ctx: &RuntimeContext,
) -> EventMeshPipelineResult {
    let mut trace = MeshTrace::default();
    let mut diagnostics = Vec::new();
    let mut matched_subscribers = Vec::new();

    if let Err(err) = validate_workspace(files) {
        let msg = err.to_string();
        diagnostics.push(PlaygroundDiagnostic {
            code: "SANDBOX001".to_owned(),
            severity: DiagnosticSeverity::Error,
            message: msg,
            file: "workspace".to_owned(),
            line: 1,
            column: 1,
            end_line: None,
            end_column: None,
            quick_fix: None,
        });
        let event = CloudEvent::new(
            "evt-0000",
            input
                .source
                .unwrap_or_else(|| "sap.platform.sandbox/aem".to_owned()),
            input.event_type,
            input.topic,
            input.data,
        );
        return EventMeshPipelineResult {
            ok: false,
            event,
            matched_subscribers,
            rag_result: None,
            trace,
            diagnostics,
        };
    }

    let mut topology = default_topology();
    topology.target.user = ctx.effective_user().to_owned();
    merge_workspace_destinations(files, &mut topology, &mut diagnostics);
    let vcap_services = topology.generate_vcap_services(None);

    let mut broker = default_event_broker();
    let custom_subs = parse_workspace_event_subscriptions(files, &mut diagnostics);
    for sub in &custom_subs {
        broker.subscribe(&sub.queue, &sub.pattern);
    }

    // Also allow lightweight `# subscribe: <topic/pattern>` annotations inside Python files
    let mut py_inline_subs: Vec<CustomEventSubscription> = Vec::new();
    for f in files {
        if !f.name.to_ascii_lowercase().ends_with(".py") {
            continue;
        }
        for line in f.content.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed
                .strip_prefix("# subscribe:")
                .or_else(|| trimmed.strip_prefix("#subscribe:"))
            {
                let pattern = rest.trim();
                if !pattern.is_empty() {
                    let stem = f
                        .name
                        .rsplit('/')
                        .next()
                        .unwrap_or(&f.name)
                        .trim_end_matches(".py");
                    let queue = format!("{stem}-q");
                    broker.subscribe(&queue, pattern);
                    py_inline_subs.push(CustomEventSubscription {
                        queue,
                        pattern: pattern.to_owned(),
                        file: Some(f.name.clone()),
                        runtime: Some("python".to_owned()),
                    });
                }
            }
        }
    }

    let all_custom_subs: Vec<CustomEventSubscription> =
        custom_subs.into_iter().chain(py_inline_subs).collect();

    let (mut event, deliveries) = broker.publish(&input.topic, input.data, input.source.as_deref());
    if !input.event_type.trim().is_empty() {
        event.event_type = input.event_type;
    }

    trace.record(
        "SAP Integration Suite, advanced event mesh",
        "platform",
        "publish_cloudevent",
        event.topic.clone(),
        200,
        format!(
            "Published CloudEvent '{}' (type='{}') to topic '{}'; matched {} subscription(s).",
            event.id,
            event.event_type,
            event.topic,
            deliveries.len()
        ),
        Some(json!({
            "eventId": event.id,
            "eventType": event.event_type,
            "topic": event.topic,
            "matchedQueues": deliveries.iter().map(|d| d.queue.clone()).collect::<Vec<_>>(),
        })),
    );

    let event_json = serde_json::to_string(&event).unwrap_or_else(|_| "{}".to_owned());
    let event_data_json = serde_json::to_string(&event.data).unwrap_or_else(|_| "{}".to_owned());
    let vcap_json = serde_json::to_string(&vcap_services).unwrap_or_else(|_| "{}".to_owned());

    let py_files: Vec<&WorkspaceFile> = files
        .iter()
        .filter(|f| f.name.to_ascii_lowercase().ends_with(".py"))
        .collect();
    let default_py_file = select_event_python_subscriber(&py_files);

    let cleaned_query = query_after.map(str::trim).filter(|q| !q.is_empty());
    let mut rag_result: Option<Value> = None;
    let mut executed_py_files: BTreeSet<String> = BTreeSet::new();

    // Decide whether a dedicated AI/grounding queue exists among the matched deliveries
    let has_dedicated_ai_queue = deliveries.iter().any(|d| {
        let q = d.queue.to_ascii_lowercase();
        q.contains("ai") || q.contains("grounding") || q.contains("rag") || q.contains("vector")
    });

    for delivery in &deliveries {
        let custom_match = all_custom_subs
            .iter()
            .find(|s| s.queue == delivery.queue && topic_matches(&s.pattern, &event.topic));

        let mapped_py_file: Option<&WorkspaceFile> = if let Some(cm) = custom_match {
            if cm
                .runtime
                .as_deref()
                .is_some_and(|r| !r.eq_ignore_ascii_case("python"))
            {
                None
            } else if let Some(ref fname) = cm.file {
                files
                    .iter()
                    .find(|f| f.name.eq_ignore_ascii_case(fname))
                    .or(default_py_file)
            } else {
                default_py_file
            }
        } else {
            let q_lower = delivery.queue.to_ascii_lowercase();
            let is_ai_queue = q_lower.contains("ai")
                || q_lower.contains("grounding")
                || q_lower.contains("rag")
                || q_lower.contains("vector")
                || q_lower.contains("py");
            if let Some(py) = default_py_file
                && (is_ai_queue
                    || (!has_dedicated_ai_queue && !executed_py_files.contains(&py.name)))
            {
                Some(py)
            } else {
                None
            }
        };

        if let Some(py_file) = mapped_py_file {
            if executed_py_files.contains(&py_file.name) && custom_match.is_none() {
                matched_subscribers.push(SubscriberExecution {
                    name: delivery.queue.clone(),
                    runtime: "platform".to_owned(),
                    topic_pattern: delivery.matched_pattern.clone(),
                    status: 200,
                    console: Vec::new(),
                    detail: format!(
                        "Delivered CloudEvent '{}' to queue '{}' (pattern '{}').",
                        event.id, delivery.queue, delivery.matched_pattern
                    ),
                });
                continue;
            }
            executed_py_files.insert(py_file.name.clone());

            let mut py_ctx = ctx.clone();
            py_ctx
                .env
                .insert("EVENT_JSON".to_owned(), event_json.clone());
            py_ctx
                .env
                .insert("EVENT_TOPIC".to_owned(), event.topic.clone());
            py_ctx
                .env
                .insert("EVENT_DATA_JSON".to_owned(), event_data_json.clone());
            py_ctx
                .env
                .insert("VCAP_SERVICES".to_owned(), vcap_json.clone());

            if let Some(rag_query) = cleaned_query
                && rag_result.is_none()
            {
                let cells = vec![
                    NotebookCellInput {
                        id: "event-subscriber".to_owned(),
                        kind: NotebookCellKind::Code,
                        source: py_file.content.clone(),
                    },
                    NotebookCellInput {
                        id: "rag-grounding-verify".to_owned(),
                        kind: NotebookCellKind::Code,
                        source: build_rag_query_cell(rag_query),
                    },
                ];
                let nb_res =
                    run_python_notebook(files, &cells, None, &py_ctx, Some(&vcap_services), None);
                for diag in nb_res.diagnostics {
                    if !diagnostics.contains(&diag) {
                        diagnostics.push(diag);
                    }
                }

                let cell1 = nb_res.cells.first();
                let sub_ok = cell1.is_some_and(|c| c.ok);
                let mut sub_console: Vec<ConsoleEntry> = cell1
                    .map(|c| {
                        c.stdout
                            .iter()
                            .map(|line| ConsoleEntry {
                                level: ConsoleLevel::Info,
                                text: line.clone(),
                                data: None,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if let Some(err_txt) = cell1.and_then(|c| c.error.clone()) {
                    sub_console.push(ConsoleEntry {
                        level: ConsoleLevel::Error,
                        text: err_txt,
                        data: None,
                    });
                }

                let sub_status = if sub_ok { 200 } else { 500 };
                let sub_detail = if sub_ok {
                    format!(
                        "Python subscriber '{}' processed CloudEvent '{}' via queue '{}' in stateful SAP HANA Cloud session.",
                        py_file.name, event.id, delivery.queue
                    )
                } else {
                    format!(
                        "Python subscriber '{}' failed on CloudEvent '{}': {}",
                        py_file.name,
                        event.id,
                        cell1
                            .and_then(|c| c.error.as_deref())
                            .unwrap_or("runtime error")
                    )
                };

                trace.record(
                    "Python Event Subscriber (SAP HANA Cloud)",
                    "python",
                    format!("consume {}", delivery.queue),
                    py_file.name.clone(),
                    sub_status,
                    sub_detail.clone(),
                    Some(json!({
                        "queue": delivery.queue,
                        "pattern": delivery.matched_pattern,
                        "fuelUsed": cell1.map_or(0, |c| c.fuel_used),
                    })),
                );

                matched_subscribers.push(SubscriberExecution {
                    name: format!("{} ({})", delivery.queue, py_file.name),
                    runtime: "python".to_owned(),
                    topic_pattern: delivery.matched_pattern.clone(),
                    status: sub_status,
                    console: sub_console,
                    detail: sub_detail,
                });

                if let Some(cell2) = nb_res.cells.get(1) {
                    if cell2.ok
                        && let Some(parsed) = extract_json_from_lines(&cell2.stdout)
                    {
                        let top_title = parsed
                            .get("topDocuments")
                            .and_then(Value::as_array)
                            .and_then(|a| a.first())
                            .and_then(|d| d.get("title"))
                            .and_then(Value::as_str)
                            .unwrap_or("N/A");
                        trace.record(
                            "SAP HANA Cloud Vector Engine RAG",
                            "python",
                            "grounding_query",
                            "SAP_DOCS_VECTORS",
                            200,
                            format!(
                                "Executed real-time RAG grounding query '{}' against live SAP_DOCS_VECTORS (top match: '{}').",
                                rag_query, top_title
                            ),
                            Some(json!({
                                "query": rag_query,
                                "topTitle": top_title,
                                "fuelUsed": cell2.fuel_used,
                            })),
                        );
                        rag_result = Some(parsed);
                    } else {
                        let rag_err = cell2.error.clone().unwrap_or_else(|| {
                            "RAG verification query produced no JSON".to_owned()
                        });
                        trace.record(
                            "SAP HANA Cloud Vector Engine RAG",
                            "python",
                            "grounding_query",
                            "SAP_DOCS_VECTORS",
                            500,
                            rag_err,
                            None,
                        );
                    }
                }
            } else {
                let py_res = run_python_workspace(
                    files,
                    Some(&py_file.name),
                    &py_ctx,
                    Some(&vcap_services),
                    None,
                );
                for diag in py_res.diagnostics {
                    if !diagnostics.contains(&diag) {
                        diagnostics.push(diag);
                    }
                }
                let sub_status = if py_res.ok { 200 } else { 500 };
                let sub_detail = if py_res.ok {
                    format!(
                        "Python subscriber '{}' processed CloudEvent '{}' via queue '{}' ({} VM steps).",
                        py_file.name, event.id, delivery.queue, py_res.fuel_used
                    )
                } else {
                    format!(
                        "Python subscriber '{}' failed on CloudEvent '{}': {}",
                        py_file.name,
                        event.id,
                        py_res.error.as_deref().unwrap_or("runtime error")
                    )
                };

                trace.record(
                    "Python Event Subscriber (SAP HANA Cloud)",
                    "python",
                    format!("consume {}", delivery.queue),
                    py_file.name.clone(),
                    sub_status,
                    sub_detail.clone(),
                    Some(json!({
                        "queue": delivery.queue,
                        "pattern": delivery.matched_pattern,
                        "fuelUsed": py_res.fuel_used,
                    })),
                );

                matched_subscribers.push(SubscriberExecution {
                    name: format!("{} ({})", delivery.queue, py_file.name),
                    runtime: "python".to_owned(),
                    topic_pattern: delivery.matched_pattern.clone(),
                    status: sub_status,
                    console: py_res.console,
                    detail: sub_detail,
                });
            }
        } else {
            let detail = format!(
                "Delivered CloudEvent '{}' to queue '{}' matching pattern '{}'.",
                event.id, delivery.queue, delivery.matched_pattern
            );
            trace.record(
                "Event Mesh Queue Delivery",
                "platform",
                format!("deliver {}", delivery.queue),
                delivery.matched_pattern.clone(),
                200,
                detail.clone(),
                Some(json!({
                    "queue": delivery.queue,
                    "pattern": delivery.matched_pattern,
                })),
            );
            matched_subscribers.push(SubscriberExecution {
                name: delivery.queue.clone(),
                runtime: "platform".to_owned(),
                topic_pattern: delivery.matched_pattern.clone(),
                status: 200,
                console: Vec::new(),
                detail,
            });
        }
    }

    // If caller requested a follow-up RAG query even when no Python subscriber matched, run it cleanly
    if let Some(rag_query) = cleaned_query
        && rag_result.is_none()
    {
        let cells = vec![NotebookCellInput {
            id: "rag-grounding-verify".to_owned(),
            kind: NotebookCellKind::Code,
            source: build_rag_query_cell(rag_query),
        }];
        let nb_res = run_python_notebook(files, &cells, None, ctx, Some(&vcap_services), None);
        for diag in nb_res.diagnostics {
            if !diagnostics.contains(&diag) {
                diagnostics.push(diag);
            }
        }
        if let Some(cell) = nb_res.cells.first()
            && cell.ok
            && let Some(parsed) = extract_json_from_lines(&cell.stdout)
        {
            trace.record(
                "SAP HANA Cloud Vector Engine RAG",
                "python",
                "grounding_query",
                "SAP_DOCS_VECTORS",
                200,
                format!("Executed RAG query '{rag_query}' against SAP_DOCS_VECTORS."),
                Some(json!({ "query": rag_query, "fuelUsed": cell.fuel_used })),
            );
            rag_result = Some(parsed);
        }
    }

    let has_errors = diagnostics
        .iter()
        .any(|d| d.severity == DiagnosticSeverity::Error);
    let all_subs_ok = matched_subscribers.iter().all(|s| s.status < 400);

    EventMeshPipelineResult {
        ok: !has_errors && all_subs_ok,
        event,
        matched_subscribers,
        rag_result,
        trace,
        diagnostics,
    }
}

fn parse_workspace_event_subscriptions(
    files: &[WorkspaceFile],
    diagnostics: &mut Vec<PlaygroundDiagnostic>,
) -> Vec<CustomEventSubscription> {
    let Some(file) = find_file(files, "event-mesh.json") else {
        return Vec::new();
    };
    let parsed: Value = match serde_json::from_str(&file.content) {
        Ok(v) => v,
        Err(err) => {
            diagnostics.push(PlaygroundDiagnostic {
                code: "EVENT_MESH_JSON_INVALID".to_owned(),
                severity: DiagnosticSeverity::Warning,
                message: format!("Invalid event-mesh.json: {err}"),
                file: file.name.clone(),
                line: 1,
                column: 1,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
            return Vec::new();
        }
    };

    let arr = if let Some(a) = parsed.as_array() {
        a.as_slice()
    } else if let Some(a) = parsed.get("subscriptions").and_then(Value::as_array) {
        a.as_slice()
    } else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for (idx, item) in arr.iter().enumerate() {
        let Some(pattern) = item
            .get("pattern")
            .or_else(|| item.get("topicPattern"))
            .or_else(|| item.get("topic"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let queue = item
            .get("queue")
            .or_else(|| item.get("name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("custom-sub-{}", idx + 1));
        let file_ref = item
            .get("file")
            .or_else(|| item.get("handler"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let runtime = item
            .get("runtime")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        out.push(CustomEventSubscription {
            queue,
            pattern: pattern.to_owned(),
            file: file_ref,
            runtime,
        });
    }
    out
}

fn select_event_python_subscriber<'a>(py_files: &[&'a WorkspaceFile]) -> Option<&'a WorkspaceFile> {
    for preferred in [
        "subscriber.py",
        "grounding.py",
        "consumer.py",
        "main.py",
        "app.py",
    ] {
        if let Some(found) = py_files.iter().find(|f| {
            let base = f
                .name
                .replace('\\', "/")
                .rsplit('/')
                .next()
                .unwrap_or(&f.name)
                .to_ascii_lowercase();
            base == preferred
        }) {
            return Some(*found);
        }
    }
    py_files.first().copied()
}

fn build_rag_query_cell(query: &str) -> String {
    let q_lit = serde_json::to_string(query).unwrap_or_else(|_| "\"\"".to_owned());
    format!(
        r#"import json
from hdbcli import dbapi
from gen_ai_hub.proxy.native.openai import embeddings, chat

__rag_query = {q_lit}
__emb = embeddings.create(model_name="text-embedding-3-small", input=__rag_query).data[0].embedding
with dbapi.connect(address="sandbox.hana.cloud.sap.internal", port=443, user="DBADMIN", password="pw") as __conn:
    __cur = __conn.cursor()
    __cur.execute(
        "SELECT TITLE, CONTENT, COSINE_SIMILARITY(EMBEDDING, TO_REAL_VECTOR(?)) AS SCORE "
        "FROM SAP_DOCS_VECTORS ORDER BY SCORE DESC LIMIT 3",
        (json.dumps(__emb),),
    )
    __hits = __cur.fetchall()

__top_docs = [{{"title": t, "content": c, "score": round(float(s), 4)}} for t, c, s in __hits]
__ctx = "\n".join([f"- {{d['title']}} (score={{d['score']}}): {{d['content']}}" for d in __top_docs])
__completion = chat.completions.create(
    model_name="gpt-4o",
    messages=[
        {{"role": "system", "content": "Answer concisely using the grounded SAP HANA Cloud Vector Engine context."}},
        {{"role": "user", "content": f"Context:\n{{__ctx}}\n\nQuestion: {{__rag_query}}"}},
    ],
    temperature=0.0,
)
print(json.dumps({{
    "query": __rag_query,
    "topDocuments": __top_docs,
    "answer": __completion.choices[0].message.content,
}}))
"#
    )
}

// ---------------------------------------------------------------------------
// MCP Gateway Simulator (CAP CDS Services -> Model Context Protocol Tools)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum GatewayToolBinding {
    ListEntity {
        service_path: String,
        entity_name: String,
    },
    GetEntity {
        service_path: String,
        entity_name: String,
        key_field: String,
        key_is_string: bool,
    },
    CreateEntity {
        service_path: String,
        entity_name: String,
    },
    UnboundAction {
        service_path: String,
        action_name: String,
        kind: ActionKind,
        params: Vec<CdsParam>,
    },
    BoundAction {
        service_path: String,
        entity_name: String,
        key_field: String,
        key_is_string: bool,
        action_name: String,
        kind: ActionKind,
        params: Vec<CdsParam>,
    },
}

/// Simulates a Model Context Protocol (MCP) Gateway exposing CAP CDS OData V4 services
/// as MCP tools (`tools/list` & `tools/call`) on **SAP Business AI Platform**.
pub fn run_mcp_gateway(
    files: &[WorkspaceFile],
    method: &str,
    tool_name: Option<&str>,
    arguments: Option<&serde_json::Value>,
    persona: Option<&str>,
    ctx: &RuntimeContext,
) -> McpGatewayResult {
    let mut trace = MeshTrace::default();
    let normalized_method = {
        let m = method.trim();
        if m.is_empty() {
            "tools/list".to_owned()
        } else {
            m.to_owned()
        }
    };

    if let Err(err) = validate_workspace(files) {
        return McpGatewayResult {
            ok: false,
            method: normalized_method,
            tools: Vec::new(),
            result: None,
            trace,
            diagnostics: vec![PlaygroundDiagnostic {
                code: "SANDBOX001".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: err.to_string(),
                file: "workspace".to_owned(),
                line: 1,
                column: 1,
                end_line: None,
                end_column: None,
                quick_fix: None,
            }],
        };
    }

    let compiled = compile_cap_workspace(files);
    let mut diagnostics = compiled.diagnostics.clone();

    let (tools, bindings) = synthesize_mcp_tools_from_model(&compiled.model);

    if normalized_method.eq_ignore_ascii_case("tools/list") {
        trace.record(
            "MCP Gateway Simulator",
            "mesh",
            "tools/list",
            "CAP OData V4 Services",
            200,
            format!(
                "Synthesized {} MCP tool(s) from {} CAP CDS service(s) on SAP Business AI Platform.",
                tools.len(),
                compiled.model.services.len()
            ),
            Some(json!({
                "serviceCount": compiled.model.services.len(),
                "toolCount": tools.len(),
            })),
        );

        let mcp_tools: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "inputSchema": t.input_schema,
                })
            })
            .collect();

        return McpGatewayResult {
            ok: compiled.ok,
            method: "tools/list".to_owned(),
            tools,
            result: Some(json!({ "tools": mcp_tools })),
            trace,
            diagnostics,
        };
    }

    if !normalized_method.eq_ignore_ascii_case("tools/call") {
        let msg = format!(
            "Unsupported MCP Gateway method '{normalized_method}'. Expected 'tools/list' or 'tools/call'."
        );
        diagnostics.push(PlaygroundDiagnostic {
            code: "MCP_UNSUPPORTED_METHOD".to_owned(),
            severity: DiagnosticSeverity::Error,
            message: msg.clone(),
            file: String::new(),
            line: 1,
            column: 1,
            end_line: None,
            end_column: None,
            quick_fix: None,
        });
        trace.record(
            "MCP Gateway Simulator",
            "mesh",
            normalized_method.clone(),
            "gateway",
            400,
            msg,
            None,
        );
        return McpGatewayResult {
            ok: false,
            method: normalized_method,
            tools,
            result: None,
            trace,
            diagnostics,
        };
    }

    let wanted = tool_name.map(str::trim).unwrap_or("");
    let matched_idx = tools.iter().position(|t| t.name == wanted).or_else(|| {
        tools
            .iter()
            .position(|t| t.name.eq_ignore_ascii_case(wanted))
    });

    let Some(idx) = matched_idx else {
        let msg = format!(
            "MCP tool '{wanted}' not found in synthesized CAP CDS catalog. Available tools: [{}].",
            tools
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        diagnostics.push(PlaygroundDiagnostic {
            code: "MCP_TOOL_NOT_FOUND".to_owned(),
            severity: DiagnosticSeverity::Error,
            message: msg.clone(),
            file: String::new(),
            line: 1,
            column: 1,
            end_line: None,
            end_column: None,
            quick_fix: None,
        });
        trace.record(
            "MCP Gateway Simulator",
            "mesh",
            format!("tools/call {wanted}"),
            "gateway",
            404,
            msg,
            None,
        );
        return McpGatewayResult {
            ok: false,
            method: "tools/call".to_owned(),
            tools,
            result: None,
            trace,
            diagnostics,
        };
    };

    let matched_tool = &tools[idx];
    let binding = &bindings[idx];
    let args_val = arguments.cloned().unwrap_or_else(|| json!({}));

    let http_req = match translate_mcp_call_to_http(binding, &args_val) {
        Ok(r) => r,
        Err(err_msg) => {
            diagnostics.push(PlaygroundDiagnostic {
                code: "MCP_INVALID_ARGUMENTS".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: err_msg.clone(),
                file: String::new(),
                line: 1,
                column: 1,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
            trace.record(
                "MCP Gateway Simulator",
                "mesh",
                format!("tools/call {}", matched_tool.name),
                matched_tool.path_template.clone(),
                400,
                err_msg,
                None,
            );
            return McpGatewayResult {
                ok: false,
                method: "tools/call".to_owned(),
                tools,
                result: None,
                trace,
                diagnostics,
            };
        }
    };

    let req_method = http_req.method.clone();
    let req_path = http_req.path.clone();

    trace.record(
        "MCP Gateway Simulator",
        "mesh",
        format!("tools/call {}", matched_tool.name),
        format!("{req_method} {req_path}"),
        200,
        format!(
            "Translated MCP tool '{}' into CAP OData V4 request {} {} on SAP Business AI Platform.",
            matched_tool.name, req_method, req_path
        ),
        Some(json!({
            "tool": matched_tool.name,
            "httpMethod": req_method,
            "httpPath": req_path,
        })),
    );

    // If workspace has no xs-app.json (or xs-app.json matches the OData path), dispatch
    // through run_mesh_request so OAuth 2.0 + CAP + nested hops are traced end-to-end.
    // Otherwise (xs-app.json only maps a custom frontend prefix), strip xs-app.json when
    // routing the direct CAP OData V4 request so the gateway still mints the persona JWT
    // and supports nested CAP -> ABAP/Python mesh calls cleanly.
    let mesh_res = if find_file(files, "xs-app.json").is_none() {
        run_mesh_request(files, http_req, persona, ctx)
    } else {
        let probe_topology = default_topology();
        let matches_approuter = find_file(files, "xs-app.json")
            .and_then(|f| {
                parse_and_validate_xs_app(&f.name, &f.content, &probe_topology.destinations).0
            })
            .is_some_and(|doc| {
                let (clean, _) = split_path_and_query(&http_req.path, &http_req.query);
                let eval = evaluate_route_with_topology(
                    &doc,
                    &http_req.method,
                    &clean,
                    None,
                    &probe_topology,
                );
                eval.matched_route_index.is_some()
            });
        if matches_approuter {
            run_mesh_request(files, http_req, persona, ctx)
        } else {
            let direct_files: Vec<WorkspaceFile> = files
                .iter()
                .filter(|f| {
                    let lower = f.name.to_ascii_lowercase();
                    !(lower == "xs-app.json" || lower.ends_with("/xs-app.json"))
                })
                .cloned()
                .collect();
            run_mesh_request(&direct_files, http_req, persona, ctx)
        }
    };

    for hop in mesh_res.trace.hops {
        trace.record(
            hop.component,
            hop.runtime,
            hop.action,
            hop.target,
            hop.status,
            hop.detail,
            hop.metadata,
        );
    }
    for diag in mesh_res.diagnostics {
        if !diagnostics.contains(&diag) {
            diagnostics.push(diag);
        }
    }

    let structured = mesh_res
        .response
        .json
        .clone()
        .unwrap_or_else(|| json!({ "body": mesh_res.response.body }));
    let is_error = mesh_res.response.status >= 400;
    let call_result = json!({
        "toolName": matched_tool.name,
        "httpMethod": req_method,
        "httpPath": req_path,
        "status": mesh_res.response.status,
        "content": [{ "type": "text", "text": mesh_res.response.body }],
        "structuredContent": structured,
        "isError": is_error,
    });

    McpGatewayResult {
        ok: mesh_res.ok && !is_error,
        method: "tools/call".to_owned(),
        tools,
        result: Some(call_result),
        trace,
        diagnostics,
    }
}

fn synthesize_mcp_tools_from_model(
    model: &CdsModel,
) -> (Vec<McpGatewayTool>, Vec<GatewayToolBinding>) {
    let mut tools = Vec::new();
    let mut bindings = Vec::new();
    let mut used_names: BTreeSet<String> = BTreeSet::new();

    for svc in model.services.values() {
        let base_path = svc.path.trim_end_matches('/');
        for entity in &svc.entities {
            let fields = resolve_entity_fields(model, entity);
            let (key_field, key_is_string) = resolve_primary_key(&fields);
            let is_readonly = entity
                .annotations
                .get("readonly")
                .is_some_and(|v| v == &Value::Bool(true));

            // 1. list_<Entity>
            let list_name = unique_tool_name(
                &mut used_names,
                &format!("list_{}", entity.short_name),
                &svc.short_name,
            );
            tools.push(McpGatewayTool {
                name: list_name,
                description: format!(
                    "List {} records from CAP service {} ({}) with optional OData V4 query parameters.",
                    entity.short_name, svc.short_name, svc.path
                ),
                service_name: svc.name.clone(),
                service_path: svc.path.clone(),
                http_method: "GET".to_owned(),
                path_template: format!("{base_path}/{}", entity.short_name),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "top": { "type": "integer", "description": "OData $top limit" },
                        "skip": { "type": "integer", "description": "OData $skip offset" },
                        "filter": { "type": "string", "description": "OData $filter expression" },
                        "orderby": { "type": "string", "description": "OData $orderby clause" },
                        "select": { "type": "string", "description": "Comma-separated OData $select fields" },
                        "expand": { "type": "string", "description": "OData $expand navigation properties" },
                        "search": { "type": "string", "description": "Free-text OData $search term" }
                    }
                }),
            });
            bindings.push(GatewayToolBinding::ListEntity {
                service_path: base_path.to_owned(),
                entity_name: entity.short_name.clone(),
            });

            // 2. get_<Entity>
            let get_name = unique_tool_name(
                &mut used_names,
                &format!("get_{}", entity.short_name),
                &svc.short_name,
            );
            let key_json_type = if key_is_string { "string" } else { "integer" };
            tools.push(McpGatewayTool {
                name: get_name,
                description: format!(
                    "Fetch a single {} entity by key '{}' from CAP service {}.",
                    entity.short_name, key_field, svc.short_name
                ),
                service_name: svc.name.clone(),
                service_path: svc.path.clone(),
                http_method: "GET".to_owned(),
                path_template: format!("{base_path}/{}({{{key_field}}})", entity.short_name),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        &key_field: { "type": key_json_type, "description": format!("Primary key '{key_field}'") },
                        "expand": { "type": "string", "description": "Optional OData $expand navigation properties" }
                    },
                    "required": [&key_field]
                }),
            });
            bindings.push(GatewayToolBinding::GetEntity {
                service_path: base_path.to_owned(),
                entity_name: entity.short_name.clone(),
                key_field: key_field.clone(),
                key_is_string,
            });

            // 3. create_<Entity> (for writable non-view entities)
            if !is_readonly && !entity.is_view {
                let create_name = unique_tool_name(
                    &mut used_names,
                    &format!("create_{}", entity.short_name),
                    &svc.short_name,
                );
                let (props, required) = build_create_entity_schema(&fields);
                tools.push(McpGatewayTool {
                    name: create_name,
                    description: format!(
                        "Create a new {} record in CAP service {} via HTTP POST.",
                        entity.short_name, svc.short_name
                    ),
                    service_name: svc.name.clone(),
                    service_path: svc.path.clone(),
                    http_method: "POST".to_owned(),
                    path_template: format!("{base_path}/{}", entity.short_name),
                    input_schema: json!({
                        "type": "object",
                        "properties": props,
                        "required": required,
                    }),
                });
                bindings.push(GatewayToolBinding::CreateEntity {
                    service_path: base_path.to_owned(),
                    entity_name: entity.short_name.clone(),
                });
            }

            // 4. Bound actions / functions on the entity
            for action in &entity.actions {
                push_action_tool(
                    &mut tools,
                    &mut bindings,
                    &mut used_names,
                    svc,
                    Some((entity, &key_field, key_is_string)),
                    action,
                );
            }
        }

        // 5. Unbound service actions & functions
        for action in &svc.actions {
            push_action_tool(
                &mut tools,
                &mut bindings,
                &mut used_names,
                svc,
                None,
                action,
            );
        }
    }

    (tools, bindings)
}

fn push_action_tool(
    tools: &mut Vec<McpGatewayTool>,
    bindings: &mut Vec<GatewayToolBinding>,
    used_names: &mut BTreeSet<String>,
    svc: &CdsService,
    bound: Option<(&CdsEntity, &str, bool)>,
    action: &CdsAction,
) {
    let base_path = svc.path.trim_end_matches('/');
    let http_method = match action.kind {
        ActionKind::Action => "POST",
        ActionKind::Function => "GET",
    };

    let mut props = Map::new();
    let mut required = Vec::new();
    if let Some((_, key_field, key_is_string)) = bound {
        props.insert(
            key_field.to_owned(),
            json!({
                "type": if key_is_string { "string" } else { "integer" },
                "description": format!("Bound entity key '{key_field}'")
            }),
        );
        required.push(json!(key_field));
    }
    for param in &action.params {
        props.insert(param.name.clone(), cds_param_to_json_schema(param));
        required.push(json!(param.name));
    }

    if let Some((entity, key_field, key_is_string)) = bound {
        let name = unique_tool_name(
            used_names,
            &format!("{}_{}", entity.short_name, action.name),
            &svc.short_name,
        );
        tools.push(McpGatewayTool {
            name,
            description: format!(
                "Invoke bound CAP {} '{}' on {} in service {}.",
                if action.kind == ActionKind::Action {
                    "action"
                } else {
                    "function"
                },
                action.name,
                entity.short_name,
                svc.short_name
            ),
            service_name: svc.name.clone(),
            service_path: svc.path.clone(),
            http_method: http_method.to_owned(),
            path_template: format!(
                "{base_path}/{}({{{key_field}}})/{}",
                entity.short_name, action.name
            ),
            input_schema: json!({
                "type": "object",
                "properties": props,
                "required": required,
            }),
        });
        bindings.push(GatewayToolBinding::BoundAction {
            service_path: base_path.to_owned(),
            entity_name: entity.short_name.clone(),
            key_field: key_field.to_owned(),
            key_is_string,
            action_name: action.name.clone(),
            kind: action.kind,
            params: action.params.clone(),
        });
    } else {
        let name = unique_tool_name(used_names, &action.name, &svc.short_name);
        tools.push(McpGatewayTool {
            name,
            description: format!(
                "Invoke CAP {} '{}' on service {} ({}).",
                if action.kind == ActionKind::Action {
                    "action"
                } else {
                    "function"
                },
                action.name,
                svc.short_name,
                svc.path
            ),
            service_name: svc.name.clone(),
            service_path: svc.path.clone(),
            http_method: http_method.to_owned(),
            path_template: format!("{base_path}/{}", action.name),
            input_schema: json!({
                "type": "object",
                "properties": props,
                "required": required,
            }),
        });
        bindings.push(GatewayToolBinding::UnboundAction {
            service_path: base_path.to_owned(),
            action_name: action.name.clone(),
            kind: action.kind,
            params: action.params.clone(),
        });
    }
}

fn unique_tool_name(used: &mut BTreeSet<String>, preferred: &str, svc_prefix: &str) -> String {
    if used.insert(preferred.to_owned()) {
        return preferred.to_owned();
    }
    let prefixed = format!("{svc_prefix}_{preferred}");
    if used.insert(prefixed.clone()) {
        return prefixed;
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{prefixed}_{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        n += 1;
    }
}

fn resolve_entity_fields(model: &CdsModel, entity: &CdsEntity) -> Vec<CdsField> {
    if !entity.fields.is_empty() {
        return entity.fields.clone();
    }
    if let Some(ref target) = entity.projection_on {
        if let Some(found) = model.entities.get(target) {
            return found.fields.clone();
        }
        if let Some(found) = model
            .entities
            .values()
            .find(|e| e.short_name.eq_ignore_ascii_case(target))
        {
            return found.fields.clone();
        }
    }
    Vec::new()
}

fn resolve_primary_key(fields: &[CdsField]) -> (String, bool) {
    if let Some(kf) = fields.iter().find(|f| f.is_key) {
        let is_str = is_string_cds_type(&kf.type_name);
        return (kf.name.clone(), is_str);
    }
    if let Some(id_f) = fields.iter().find(|f| f.name.eq_ignore_ascii_case("ID")) {
        return (id_f.name.clone(), is_string_cds_type(&id_f.type_name));
    }
    ("ID".to_owned(), false)
}

fn is_string_cds_type(type_name: &str) -> bool {
    let lower = type_name.to_ascii_lowercase();
    lower.contains("string")
        || lower.contains("uuid")
        || lower.contains("date")
        || lower.contains("time")
}

fn build_create_entity_schema(fields: &[CdsField]) -> (Map<String, Value>, Vec<Value>) {
    let mut props = Map::new();
    let mut required = Vec::new();
    for field in fields {
        if field.is_virtual || field.is_many {
            continue;
        }
        let lower_t = field.type_name.to_ascii_lowercase();
        if lower_t.contains("association") || lower_t.contains("composition") {
            let fk = format!("{}_ID", field.name);
            props.insert(fk, json!({ "type": "string", "description": format!("Foreign key for {}", field.name) }));
            continue;
        }
        props.insert(
            field.name.clone(),
            cds_type_to_json_schema(&field.type_name),
        );
        if (field.not_null || field.is_key)
            && field.default_value.is_none()
            && !lower_t.contains("uuid")
        {
            required.push(json!(field.name));
        }
    }
    (props, required)
}

fn cds_param_to_json_schema(param: &CdsParam) -> Value {
    let base = cds_type_to_json_schema(&param.type_name);
    if param.is_array {
        json!({ "type": "array", "items": base })
    } else {
        base
    }
}

fn cds_type_to_json_schema(type_name: &str) -> Value {
    let lower = type_name.trim().to_ascii_lowercase();
    let short = lower.strip_prefix("cds.").unwrap_or(&lower);
    match short {
        "integer" | "int16" | "int32" | "int64" | "uint8" => json!({ "type": "integer" }),
        "decimal" | "double" | "number" => json!({ "type": "number" }),
        "boolean" => json!({ "type": "boolean" }),
        "vector" => json!({ "type": "array", "items": { "type": "number" } }),
        _ => json!({ "type": "string" }),
    }
}

fn translate_mcp_call_to_http(
    binding: &GatewayToolBinding,
    args: &Value,
) -> Result<VirtualHttpRequest, String> {
    let obj = args.as_object();
    match binding {
        GatewayToolBinding::ListEntity {
            service_path,
            entity_name,
        } => {
            let mut query = BTreeMap::new();
            if let Some(map) = obj {
                for (k, v) in map {
                    let Some(s) = value_as_plain_string(v) else {
                        continue;
                    };
                    let odata_key = match k.as_str() {
                        "top" | "$top" => "$top",
                        "skip" | "$skip" => "$skip",
                        "filter" | "$filter" => "$filter",
                        "orderby" | "$orderby" => "$orderby",
                        "select" | "$select" => "$select",
                        "expand" | "$expand" => "$expand",
                        "search" | "$search" => "$search",
                        "count" | "$count" => "$count",
                        other => other,
                    };
                    query.insert(odata_key.to_owned(), s);
                }
            }
            let path = reconstruct_path(&format!("{service_path}/{entity_name}"), &query);
            Ok(VirtualHttpRequest {
                method: "GET".to_owned(),
                path,
                headers: BTreeMap::new(),
                query,
                body: None,
                user: None,
                roles: Vec::new(),
                scopes: Vec::new(),
            })
        }
        GatewayToolBinding::GetEntity {
            service_path,
            entity_name,
            key_field,
            key_is_string,
        } => {
            let key_val = extract_key_arg(obj, key_field)?;
            let formatted_key = format_odata_key_literal(&key_val, *key_is_string);
            let mut query = BTreeMap::new();
            if let Some(expand) = obj
                .and_then(|m| m.get("expand").or_else(|| m.get("$expand")))
                .and_then(Value::as_str)
            {
                query.insert("$expand".to_owned(), expand.to_owned());
            }
            let base = format!("{service_path}/{entity_name}({formatted_key})");
            let path = reconstruct_path(&base, &query);
            Ok(VirtualHttpRequest {
                method: "GET".to_owned(),
                path,
                headers: BTreeMap::new(),
                query,
                body: None,
                user: None,
                roles: Vec::new(),
                scopes: Vec::new(),
            })
        }
        GatewayToolBinding::CreateEntity {
            service_path,
            entity_name,
        } => Ok(VirtualHttpRequest {
            method: "POST".to_owned(),
            path: format!("{service_path}/{entity_name}"),
            headers: BTreeMap::from([("content-type".to_owned(), "application/json".to_owned())]),
            query: BTreeMap::new(),
            body: Some(args.to_string()),
            user: None,
            roles: Vec::new(),
            scopes: Vec::new(),
        }),
        GatewayToolBinding::UnboundAction {
            service_path,
            action_name,
            kind,
            params,
        } => match kind {
            ActionKind::Action => Ok(VirtualHttpRequest {
                method: "POST".to_owned(),
                path: format!("{service_path}/{action_name}"),
                headers: BTreeMap::from([(
                    "content-type".to_owned(),
                    "application/json".to_owned(),
                )]),
                query: BTreeMap::new(),
                body: Some(args.to_string()),
                user: None,
                roles: Vec::new(),
                scopes: Vec::new(),
            }),
            ActionKind::Function => {
                let param_str = format_odata_function_params(params, obj);
                Ok(VirtualHttpRequest::get(format!(
                    "{service_path}/{action_name}({param_str})"
                )))
            }
        },
        GatewayToolBinding::BoundAction {
            service_path,
            entity_name,
            key_field,
            key_is_string,
            action_name,
            kind,
            params,
        } => {
            let key_val = extract_key_arg(obj, key_field)?;
            let formatted_key = format_odata_key_literal(&key_val, *key_is_string);
            match kind {
                ActionKind::Action => {
                    let mut body_map = obj.cloned().unwrap_or_default();
                    body_map.remove(key_field);
                    Ok(VirtualHttpRequest {
                        method: "POST".to_owned(),
                        path: format!(
                            "{service_path}/{entity_name}({formatted_key})/{action_name}"
                        ),
                        headers: BTreeMap::from([(
                            "content-type".to_owned(),
                            "application/json".to_owned(),
                        )]),
                        query: BTreeMap::new(),
                        body: Some(Value::Object(body_map).to_string()),
                        user: None,
                        roles: Vec::new(),
                        scopes: Vec::new(),
                    })
                }
                ActionKind::Function => {
                    let param_str = format_odata_function_params(params, obj);
                    Ok(VirtualHttpRequest::get(format!(
                        "{service_path}/{entity_name}({formatted_key})/{action_name}({param_str})"
                    )))
                }
            }
        }
    }
}

fn extract_key_arg(obj: Option<&Map<String, Value>>, key_field: &str) -> Result<Value, String> {
    let Some(map) = obj else {
        return Err(format!("Missing required key argument '{key_field}'."));
    };
    if let Some(v) = map
        .get(key_field)
        .or_else(|| map.get("id"))
        .or_else(|| map.get("ID"))
        .or_else(|| {
            map.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key_field))
                .map(|(_, v)| v)
        })
        && !v.is_null()
    {
        return Ok(v.clone());
    }
    Err(format!("Missing required key argument '{key_field}'."))
}

fn format_odata_key_literal(val: &Value, is_string: bool) -> String {
    match val {
        Value::Number(n) if !is_string => n.to_string(),
        Value::String(s) => {
            if !is_string && s.parse::<i64>().is_ok() {
                s.clone()
            } else {
                format!("'{}'", s.replace('\'', "''"))
            }
        }
        other => format!("'{}'", other.to_string().replace('\'', "''")),
    }
}

fn format_odata_function_params(params: &[CdsParam], obj: Option<&Map<String, Value>>) -> String {
    let Some(map) = obj else {
        return String::new();
    };
    let mut parts = Vec::new();
    for p in params {
        if let Some(val) = map.get(&p.name)
            && !val.is_null()
        {
            let lit = format_odata_key_literal(val, is_string_cds_type(&p.type_name));
            parts.push(format!("{}={lit}", p.name));
        }
    }
    parts.join(",")
}

// ---------------------------------------------------------------------------
// End-to-End Virtual SAP Business AI Platform Mesh Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn wf(name: &str, content: &str) -> WorkspaceFile {
        WorkspaceFile {
            name: name.to_owned(),
            lang: None,
            content: content.to_owned(),
        }
    }

    fn side_by_side_mesh_workspace() -> Vec<WorkspaceFile> {
        vec![
            wf(
                "xs-security.json",
                r#"{
  "xsappname": "bookshop-mesh",
  "tenant-mode": "dedicated",
  "scopes": [
    { "name": "$XSAPPNAME.Viewer", "description": "Read catalog" },
    { "name": "$XSAPPNAME.Admin", "description": "Administer catalog & ABAP flight extensions" }
  ],
  "role-templates": [
    { "name": "Viewer", "scope-references": ["$XSAPPNAME.Viewer"] },
    { "name": "Admin", "scope-references": ["$XSAPPNAME.Viewer", "$XSAPPNAME.Admin"] }
  ]
}"#,
            ),
            wf(
                "xs-app.json",
                r#"{
  "welcomeFile": "/index.html",
  "authenticationMethod": "route",
  "routes": [
    {
      "source": "^/api/admin/(.*)$",
      "target": "/odata/v4/catalog/$1",
      "destination": "cap-bookshop",
      "authenticationType": "xsuaa",
      "scope": "$XSAPPNAME.Admin"
    },
    {
      "source": "^/api/(.*)$",
      "target": "/odata/v4/catalog/$1",
      "destination": "cap-bookshop",
      "authenticationType": "xsuaa",
      "scope": ["$XSAPPNAME.Viewer", "$XSAPPNAME.Admin"]
    },
    {
      "source": "^/public/(.*)$",
      "target": "/$1",
      "localDir": "resources",
      "authenticationType": "none"
    }
  ]
}"#,
            ),
            wf(
                "db/schema.cds",
                r#"
namespace my.bookshop;
entity Books {
  key ID : Integer;
  title  : String(111);
  stock  : Integer;
  price  : Decimal(9,2);
}
"#,
            ),
            wf(
                "srv/cat-service.cds",
                r#"
using { my.bookshop as my } from '../db/schema';
service CatalogService @(path: '/odata/v4/catalog') {
  entity Books as projection on my.Books;
  function getFlights(carrier: String) returns array of {
    CARRIER_ID : String;
    CONNECTION_ID : String;
    PRICE : Decimal(9,2);
  };
}
"#,
            ),
            wf(
                "srv/cat-service.js",
                r#"
const cds = require('@sap/cds');
module.exports = cds.service.impl(async function() {
  this.on('getFlights', async (req) => {
    const abap = await cds.connect.to('abap-flight-rap');
    const carrier = req.data.carrier || 'LH';
    const flights = await abap.get(`/odata/v4/ZUI_FLIGHT/Flights?$filter=CARRIER_ID eq '${carrier}'&$top=2`);
    console.log(`Fetched ${flights.value.length} flights from ABAP Cloud for carrier ${carrier}`);
    return flights.value;
  });
});
"#,
            ),
        ]
    }

    #[test]
    fn anonymous_user_blocked_with_401_at_approuter_before_reaching_cap() {
        let files = side_by_side_mesh_workspace();
        let res = run_mesh_request(
            &files,
            VirtualHttpRequest::get("/api/Books"),
            Some("anonymous"),
            &RuntimeContext::default(),
        );
        assert!(!res.ok);
        assert_eq!(res.response.status, 401);
        assert_eq!(res.trace.hops.len(), 2);
        assert!(res.trace.hops[0].component.contains("OAuth 2.0"));
        assert!(res.trace.hops[1].component.contains("AppRouter"));
        assert_eq!(res.trace.hops[1].status, 401);
        assert!(
            !res.trace.hops.iter().any(|h| h.runtime == "cap"),
            "anonymous request must be blocked before reaching CAP"
        );
    }

    #[test]
    fn viewer_user_blocked_with_403_on_admin_scoped_route() {
        let files = side_by_side_mesh_workspace();
        let res = run_mesh_request(
            &files,
            VirtualHttpRequest::get("/api/admin/getFlights(carrier='LH')"),
            Some("viewer"),
            &RuntimeContext::default(),
        );
        assert!(!res.ok);
        assert_eq!(res.response.status, 403);
        assert_eq!(res.trace.hops.len(), 2);
        assert_eq!(res.trace.hops[1].status, 403);
        assert!(
            !res.trace.hops.iter().any(|h| h.runtime == "cap"),
            "viewer lacking Admin scope must be blocked at AppRouter"
        );
    }

    #[test]
    fn admin_end_to_end_approuter_xsuaa_destination_cap_to_abap_dmo_flight() {
        let files = side_by_side_mesh_workspace();
        let res = run_mesh_request(
            &files,
            VirtualHttpRequest::get("/api/admin/getFlights(carrier='LH')"),
            Some("admin"),
            &RuntimeContext::default(),
        );
        assert!(
            res.ok,
            "expected 200 OK, got {} body={}",
            res.response.status, res.response.body
        );
        assert_eq!(res.response.status, 200);

        let body = res.response.json.expect("JSON response");
        let flights = body["value"].as_array().expect("value array");
        assert_eq!(flights.len(), 2);
        assert_eq!(flights[0]["CARRIER_ID"], "LH");
        assert_eq!(flights[1]["CARRIER_ID"], "LH");

        // Verify full causal hop chain:
        // 1. OAuth 2.0 / XSUAA -> 2. AppRouter -> 3. Destination (cap-bookshop)
        // -> 4. CAP Node.js -> 5. Destination (abap-flight-rap) -> 6. ABAP Cloud /DMO/FLIGHT
        let components: Vec<&str> = res
            .trace
            .hops
            .iter()
            .map(|h| h.component.as_str())
            .collect();
        assert_eq!(res.trace.hops.len(), 6, "hops: {components:?}");
        assert!(components[0].contains("OAuth 2.0"));
        assert!(components[1].contains("AppRouter"));
        assert!(components[2].contains("Destination"));
        assert_eq!(res.trace.hops[3].runtime, "cap");
        assert!(components[4].contains("Destination"));
        assert_eq!(res.trace.hops[5].runtime, "abap");
        assert_eq!(res.trace.hops[5].target, "/DMO/FLIGHT");

        // Verify approved SAP Business AI Platform naming (never "BTP")
        for hop in &res.trace.hops {
            assert!(
                !hop.component.contains("BTP"),
                "forbidden BTP in hop component: {}",
                hop.component
            );
            assert!(
                !hop.detail.contains("BTP"),
                "forbidden BTP in hop detail: {}",
                hop.detail
            );
        }
    }

    #[test]
    fn python_calls_cap_odata_v4_through_requests_over_virtual_mesh() {
        let files = vec![
            wf(
                "db/schema.cds",
                r#"
namespace my.bookshop;
entity Books {
  key ID : Integer;
  title  : String(111);
  stock  : Integer;
  price  : Decimal(9,2);
}
"#,
            ),
            wf(
                "srv/cat-service.cds",
                r#"
using { my.bookshop as my } from '../db/schema';
service CatalogService @(path: '/odata/v4/catalog') {
  entity Books as projection on my.Books;
}
"#,
            ),
            wf(
                "main.py",
                r#"
import json
import requests

resp = requests.get("http://cap-bookshop/odata/v4/catalog/Books?$top=2&$orderby=ID asc")
books = resp.json()["value"]
summary = {
    "status": resp.status_code,
    "count": len(books),
    "firstTitle": books[0]["title"],
}
print(json.dumps(summary))
"#,
            ),
        ];

        let res = run_mesh_request(
            &files,
            VirtualHttpRequest::get("/ai/summarize-books"),
            Some("developer"),
            &RuntimeContext::default(),
        );
        assert!(
            res.ok,
            "python->cap mesh failed: {} {}",
            res.response.status, res.response.body
        );
        assert_eq!(res.response.status, 200);
        let payload = res.response.json.expect("JSON response from Python");
        assert_eq!(payload["status"], 200);
        assert_eq!(payload["count"], 2);
        assert_eq!(payload["firstTitle"], "Wuthering Heights");

        assert!(res.trace.hops.iter().any(|h| h.runtime == "python"));
        assert!(res.trace.hops.iter().any(|h| h.runtime == "cap"));
        assert!(res.fuel_used > 0);
    }

    #[test]
    fn static_local_dir_route_serves_200() {
        let mut files = side_by_side_mesh_workspace();
        files.push(wf(
            "resources/index.html",
            "<h1>SAP Business AI Platform</h1>",
        ));
        let res = run_mesh_request(
            &files,
            VirtualHttpRequest::get("/public/index.html"),
            Some("anonymous"),
            &RuntimeContext::default(),
        );
        assert!(res.ok);
        assert_eq!(res.response.status, 200);
        assert!(res.response.body.contains("SAP Business AI Platform"));
        assert!(
            res.trace
                .hops
                .iter()
                .any(|h| h.component.contains("localDir"))
        );
    }

    // -----------------------------------------------------------------------
    // v0.2.0 Unit Tests: A2A Discovery, Event Mesh Grounding, MCP Gateway
    // -----------------------------------------------------------------------

    #[test]
    fn a2a_well_known_agent_json_discovery_from_python_and_synthesized_cap() {
        // 1. Python AgentCard execution
        let py_agent = wf(
            "agent.py",
            r#"
from a2a import AgentCard, AgentSkill

card = AgentCard(
    name="SAP Flight Concierge",
    description="Answers flight queries on SAP Business AI Platform",
    url="https://flight-agent.sandbox.sap.internal/a2a",
    skills=[
        AgentSkill(
            id="flight-lookup",
            name="Flight Lookup",
            description="Search /DMO/FLIGHT records",
            tags=["hana", "flight"],
        )
    ],
)
print(card.to_well_known_json())
"#,
        );
        let py_res = run_mesh_request(
            &[py_agent],
            VirtualHttpRequest::get("/.well-known/agent.json"),
            Some("developer"),
            &RuntimeContext::default(),
        );
        assert!(py_res.ok, "body: {}", py_res.response.body);
        assert_eq!(py_res.response.status, 200);
        let py_card = py_res.response.json.expect("JSON agent card");
        assert_eq!(py_card["name"], "SAP Flight Concierge");
        assert_eq!(py_card["wellKnownPath"], "/.well-known/agent.json");
        assert_eq!(py_card["skills"].as_array().unwrap().len(), 1);
        assert!(
            py_res
                .trace
                .hops
                .iter()
                .any(|h| h.component == "A2A Agent Discovery" && h.status == 200)
        );

        // 2. Synthesized AgentCard from CAP workspace
        let cap_files = side_by_side_mesh_workspace();
        let cap_res = run_mesh_request(
            &cap_files,
            VirtualHttpRequest::get("/api/.well-known/agent.json"),
            Some("admin"),
            &RuntimeContext::default(),
        );
        assert!(cap_res.ok);
        assert_eq!(cap_res.response.status, 200);
        let cap_card = cap_res.response.json.expect("synthesized JSON card");
        assert_eq!(cap_card["name"], "CatalogService A2A Agent");
        let skill_ids: Vec<&str> = cap_card["skills"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["id"].as_str())
            .collect();
        assert!(skill_ids.contains(&"query-books"));
        assert!(skill_ids.contains(&"invoke-getflights"));
        assert!(!cap_res.response.body.contains("BTP"));
    }

    #[test]
    fn event_mesh_realtime_grounding_pipeline_upserts_vector_and_answers_rag_query() {
        let subscriber_py = wf(
            "subscriber.py",
            r#"
import json
import os
from hdbcli import dbapi
from gen_ai_hub.proxy.native.openai import embeddings

evt = json.loads(os.getenv("EVENT_JSON", "{}"))
data = evt.get("data", {})
title = data.get("title", "Realtime Event")
content = data.get("content", "")
vec = embeddings.create(model_name="text-embedding-3-small", input=f"{title} {content}").data[0].embedding

with dbapi.connect(address="sandbox.hana.cloud.sap.internal", port=443, user="DBADMIN", password="pw") as conn:
    cur = conn.cursor()
    cur.execute(
        "INSERT INTO SAP_DOCS_VECTORS (ID, TITLE, CONTENT, EMBEDDING) VALUES (?, ?, ?, ?)",
        (99, title, content, json.dumps(vec)),
    )
print("GROUNDED_EVENT:", evt.get("id"), title)
"#,
        );

        let res = run_event_mesh_pipeline(
            &[subscriber_py],
            EventPipelineInput {
                topic: "sap/s4/order/created".to_owned(),
                event_type: "com.sap.s4.order.created.v1".to_owned(),
                source: Some("sap.s4.sandbox".to_owned()),
                data: json!({
                    "orderId": "SO-9001",
                    "title": "Fiori UI5 Horizon Order UX Notice",
                    "content": "Fiori UI5 Horizon frontend table annotation guide for order SO-9001 UX."
                }),
            },
            Some("Fiori UI5 Horizon frontend table annotation UX"),
            &RuntimeContext::default(),
        );

        assert!(
            res.ok,
            "pipeline failed: diags={:?}, subs={:?}",
            res.diagnostics, res.matched_subscribers
        );
        assert_eq!(res.event.specversion, "1.0");
        assert_eq!(res.event.topic, "sap/s4/order/created");
        assert!(
            res.matched_subscribers
                .iter()
                .any(|s| s.runtime == "python" && s.status == 200)
        );
        let rag = res.rag_result.expect("rag_result must be populated");
        let top_docs = rag["topDocuments"].as_array().expect("topDocuments array");
        assert_eq!(top_docs[0]["title"], "Fiori UI5 Horizon Order UX Notice");
        assert!(
            rag["answer"]
                .as_str()
                .unwrap()
                .contains("SAP Generative AI Hub")
        );
        assert!(
            res.trace
                .hops
                .iter()
                .any(|h| h.component.contains("advanced event mesh"))
        );
        assert!(
            res.trace
                .hops
                .iter()
                .any(|h| h.component == "SAP HANA Cloud Vector Engine RAG")
        );
    }

    #[test]
    fn mcp_gateway_synthesizes_cap_tools_and_executes_tools_call() {
        let mut files = side_by_side_mesh_workspace();
        files.push(wf(
            "srv/cat-service.cds",
            r#"
using { my.bookshop as my } from '../db/schema';
service CatalogService @(path: '/odata/v4/catalog') {
  entity Books as projection on my.Books;
  action submitOrder(book: Integer, quantity: Integer) returns { ok: Boolean, book: Integer, quantity: Integer };
  function getFlights(carrier: String) returns array of {
    CARRIER_ID : String;
    CONNECTION_ID : String;
    PRICE : Decimal(9,2);
  };
}
"#,
        ));
        files.push(wf(
            "srv/cat-service.js",
            r#"
const cds = require('@sap/cds');
module.exports = cds.service.impl(async function() {
  this.on('submitOrder', async (req) => {
    return { ok: true, book: req.data.book, quantity: req.data.quantity };
  });
  this.on('getFlights', async (req) => {
    const abap = await cds.connect.to('abap-flight-rap');
    const carrier = req.data.carrier || 'LH';
    const flights = await abap.get(`/odata/v4/ZUI_FLIGHT/Flights?$filter=CARRIER_ID eq '${carrier}'&$top=2`);
    return flights.value;
  });
});
"#,
        ));
        // Keep only the updated cat-service.cds and cat-service.js
        let clean_files: Vec<WorkspaceFile> = vec![
            files[0].clone(),
            files[1].clone(),
            files[2].clone(),
            files[5].clone(),
            files[6].clone(),
        ];

        // 1. tools/list
        let list_res = run_mcp_gateway(
            &clean_files,
            "tools/list",
            None,
            None,
            Some("admin"),
            &RuntimeContext::default(),
        );
        assert!(list_res.ok, "diags: {:?}", list_res.diagnostics);
        let names: Vec<&str> = list_res.tools.iter().map(|t| t.name.as_str()).collect();
        assert!(names.contains(&"list_Books"), "names: {names:?}");
        assert!(names.contains(&"get_Books"), "names: {names:?}");
        assert!(names.contains(&"create_Books"), "names: {names:?}");
        assert!(names.contains(&"submitOrder"), "names: {names:?}");
        assert!(names.contains(&"getFlights"), "names: {names:?}");

        // 2. tools/call list_Books
        let call_list = run_mcp_gateway(
            &clean_files,
            "tools/call",
            Some("list_Books"),
            Some(&json!({ "top": 2, "orderby": "ID asc" })),
            Some("admin"),
            &RuntimeContext::default(),
        );
        assert!(call_list.ok, "call_list: {:?}", call_list.result);
        let list_payload = call_list.result.unwrap();
        assert_eq!(list_payload["status"], 200);
        assert_eq!(
            list_payload["structuredContent"]["value"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // 3. tools/call submitOrder (POST action)
        let call_act = run_mcp_gateway(
            &clean_files,
            "tools/call",
            Some("submitOrder"),
            Some(&json!({ "book": 201, "quantity": 3 })),
            Some("admin"),
            &RuntimeContext::default(),
        );
        assert!(call_act.ok, "call_act: {:?}", call_act.result);
        let act_payload = call_act.result.unwrap();
        assert_eq!(act_payload["status"], 200);
        assert_eq!(act_payload["structuredContent"]["ok"], true);
        assert_eq!(act_payload["structuredContent"]["quantity"], 3);

        // 4. tools/call getFlights -> verifies nested CAP -> ABAP Cloud mesh trace!
        let call_fn = run_mcp_gateway(
            &clean_files,
            "tools/call",
            Some("getFlights"),
            Some(&json!({ "carrier": "LH" })),
            Some("admin"),
            &RuntimeContext::default(),
        );
        assert!(call_fn.ok, "call_fn: {:?}", call_fn.result);
        assert!(
            call_fn
                .trace
                .hops
                .iter()
                .any(|h| h.component == "MCP Gateway Simulator")
        );
        assert!(call_fn.trace.hops.iter().any(|h| h.runtime == "cap"));
        assert!(call_fn.trace.hops.iter().any(|h| h.runtime == "abap"));
    }

    fn tutorial_5_cap_hana_workspace() -> Vec<WorkspaceFile> {
        vec![
            wf(
                "xs-security.json",
                r#"{
  "xsappname": "MyHANAApp",
  "tenant-mode": "dedicated",
  "scopes": [
    { "name": "$XSAPPNAME.Viewer", "description": "Read interactions" },
    { "name": "$XSAPPNAME.Admin", "description": "Manage interactions" }
  ],
  "role-templates": [
    { "name": "Viewer", "scope-references": ["$XSAPPNAME.Viewer"] },
    { "name": "Admin", "scope-references": ["$XSAPPNAME.Viewer", "$XSAPPNAME.Admin"] }
  ]
}"#,
            ),
            wf(
                "app/router/xs-app.json",
                r#"{
  "welcomeFile": "/index.html",
  "authenticationMethod": "route",
  "logout": {
    "logoutEndpoint": "/app-logout",
    "logoutPage": "/index.html"
  },
  "routes": [
    {
      "source": "^/user-api(.*)",
      "target": "$1",
      "service": "sap-approuter-userapi"
    },
    {
      "source": "^/(.*)$",
      "target": "$1",
      "destination": "srv-api",
      "csrfProtection": true
    }
  ]
}"#,
            ),
            wf(
                "db/interactions.cds",
                r#"
namespace app.interactions;
entity Headers {
  key ID      : Integer;
  partner     : String(10);
  country_code: String(3);
}
"#,
            ),
            wf(
                "db/data/app.interactions-Headers.csv",
                "ID;partner;country_code\n100;BP00000001;DE\n101;BP00000002;US\n",
            ),
            wf(
                "srv/interaction_srv.cds",
                r#"
using app.interactions from '../db/interactions';
service CatalogService @(path: '/odata/v4/catalog') {
  entity Interactions_Header as projection on interactions.Headers;
}
"#,
            ),
        ]
    }

    #[test]
    fn approuter_logout_and_userapi_attributes_over_mesh() {
        let files = tutorial_5_cap_hana_workspace();

        // 1. Logout route returns 302 redirect to logoutPage
        let logout_res = run_mesh_request(
            &files,
            VirtualHttpRequest::get("/app-logout"),
            Some("admin"),
            &RuntimeContext::default(),
        );
        assert!(logout_res.ok, "logout should succeed: {}", logout_res.response.body);
        assert_eq!(logout_res.response.status, 302);
        assert_eq!(
            logout_res.response.headers.get("location").map(String::as_str),
            Some("/index.html")
        );

        // 2. Anonymous caller to /user-api/attributes -> 401 Unauthorized
        let anon_res = run_mesh_request(
            &files,
            VirtualHttpRequest::get("/user-api/attributes"),
            Some("anonymous"),
            &RuntimeContext::default(),
        );
        assert!(!anon_res.ok);
        assert_eq!(anon_res.response.status, 401);

        // 3. Authenticated admin caller to /user-api/attributes -> 200 OK JSON with email & scopes
        let admin_res = run_mesh_request(
            &files,
            VirtualHttpRequest::get("/user-api/attributes"),
            Some("admin"),
            &RuntimeContext::default(),
        );
        assert!(admin_res.ok, "admin user-api failed: {}", admin_res.response.body);
        assert_eq!(admin_res.response.status, 200);
        let admin_body = admin_res.response.json.expect("JSON user attributes");
        assert_eq!(admin_body["email"], "admin@sap.example");
        assert_eq!(admin_body["name"], "admin@sap.example");
        assert!(admin_body["firstname"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(admin_body["lastname"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(admin_body["displayName"].as_str().is_some_and(|s| s.contains("admin@sap.example")));
        let scopes: Vec<&str> = admin_body["scopes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(scopes.contains(&"MyHANAApp.Admin"));
        assert!(scopes.contains(&"MyHANAApp.Viewer"));
        assert!(
            admin_body["attributes"]["Groups"]
                .as_array()
                .is_some_and(|g| g.iter().any(|v| v == "Admin"))
        );
        assert!(
            admin_res
                .trace
                .hops
                .iter()
                .any(|h| h.component == "AppRouter User API (sap-approuter-userapi)" && h.status == 200)
        );

        // 4. Viewer caller to /user-api/currentUser -> 200 OK with viewer scope only
        let viewer_res = run_mesh_request(
            &files,
            VirtualHttpRequest::get("/user-api/currentUser"),
            Some("viewer"),
            &RuntimeContext::default(),
        );
        assert!(viewer_res.ok);
        assert_eq!(viewer_res.response.status, 200);
        let viewer_body = viewer_res.response.json.expect("JSON viewer attributes");
        assert_eq!(viewer_body["email"], "viewer@sap.example");
        let v_scopes: Vec<&str> = viewer_body["scopes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(v_scopes.contains(&"MyHANAApp.Viewer"));
        assert!(!v_scopes.contains(&"MyHANAApp.Admin"));
    }

    #[test]
    fn tutorial_5_xs_app_srv_api_routes_interactions_header_to_cap_without_destinations_json() {
        let files = tutorial_5_cap_hana_workspace();

        // Anonymous caller blocked at AppRouter (authenticationMethod: "route")
        let anon_res = run_mesh_request(
            &files,
            VirtualHttpRequest::get("/odata/v4/catalog/Interactions_Header"),
            Some("anonymous"),
            &RuntimeContext::default(),
        );
        assert!(!anon_res.ok);
        assert_eq!(anon_res.response.status, 401);

        // Authenticated admin routed through `srv-api` destination -> local CAP runtime
        let res = run_mesh_request(
            &files,
            VirtualHttpRequest::get("/odata/v4/catalog/Interactions_Header"),
            Some("admin"),
            &RuntimeContext::default(),
        );
        assert!(
            res.ok,
            "expected 200 OK for Tutorial 5 srv-api route, got {} body={} diags={:?}",
            res.response.status, res.response.body, res.diagnostics
        );
        assert_eq!(res.response.status, 200);
        assert!(
            !res.diagnostics.iter().any(|d| d.code == "APPROUTER003"),
            "implicit srv-api destination should prevent APPROUTER003 warning: {:?}",
            res.diagnostics
        );

        let payload = res.response.json.expect("OData V4 JSON payload");
        let rows = payload["value"].as_array().expect("value array");
        assert_eq!(rows.len(), 2, "expected 2 seeded Interactions_Header rows: {rows:?}");
        assert!(rows.iter().any(|r| r["partner"] == "BP00000001"));
        assert!(rows.iter().any(|r| r["partner"] == "BP00000002"));

        assert!(res.trace.hops.iter().any(|h| h.component.contains("OAuth 2.0")));
        assert!(res.trace.hops.iter().any(|h| h.component.contains("AppRouter")));
        assert!(res.trace.hops.iter().any(|h| h.target == "srv-api" && h.status == 200));
        assert!(res.trace.hops.iter().any(|h| h.runtime == "cap" && h.status == 200));
    }
}
