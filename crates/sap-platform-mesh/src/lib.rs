//! Virtual **SAP Business AI Platform Mesh** — pure-Rust, zero-OS, WebAssembly-ready
//! cross-runtime request router and hop tracer connecting:
//! - OAuth 2.0 service on SAP platform (`xs-security.json` JWT minting & scope verification)
//! - Application Router (`xs-app.json` route matching, regex capture rewriting, 401/403/404)
//! - Destination service on SAP platform & Cloud Connector (`destinations.json`, `OnPremise`)
//! - CAP Node.js Runtime (`sap-cap-playground`, supporting nested `cds.connect.to(...)`)
//! - Python SAP AI & HANA Runtime (`sap-python-playground`, supporting nested `requests.*`)
//! - ABAP Cloud RAP OData V4 (`/DMO/FLIGHT`, `/DMO/CARRIER`, `/DMO/TRAVEL`)

#![forbid(unsafe_code)]

use sap_cap_playground::run_cap_request;
use sap_platform_sim::{
    DestinationEntry, PlatformTopology, SimulatedJwt, default_topology,
    evaluate_route_with_topology, merge_workspace_destinations, mint_simulated_jwt,
    parse_and_analyze_mta, parse_and_validate_xs_app, parse_and_validate_xs_security,
    resolve_destination, simulate_mta_deploy,
};
use sap_playground_core::diagnostics::ConsoleBuffer;
use sap_playground_core::{
    ConsoleEntry, ConsoleLevel, DiagnosticSeverity, MeshTrace, PlaygroundDiagnostic,
    RuntimeContext, SeedTable, VirtualHttpRequest, VirtualHttpResponse, VirtualMeshHandler,
    WorkspaceFile, dmo_seed_tables, validate_workspace,
};
use sap_python_playground::run_python_workspace;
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
                "authenticationType": eval.authentication_type,
                "requiredScopes": eval.required_scopes,
                "missingScopes": eval.missing_scopes,
            })),
        );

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

        dispatch_path = reconstruct_path(&approuter_target, &merged_query);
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
}
