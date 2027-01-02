//! Pure-Rust, zero-OS, WebAssembly-ready simulator for **SAP Business AI Platform**
//! account topology, `btp`/`cf`/`mbt`/`curl`/`jq`/`kubectl`/`hana-cli`/`aem` CLIs,
//! SAP Cloud Management service on SAP platform (CIS) REST APIs, Kyma runtime on SAP platform,
//! Advanced Event Mesh CloudEvents v1.0 broker, `xs-security.json` OAuth 2.0 JWT minting,
//! `xs-app.json` Application Router route debugging, `mta.yaml` dependency analysis &
//! deployment, and Destination Service / Cloud Connector resolution.

#![forbid(unsafe_code)]

pub mod approuter;
pub mod cis_api;
pub mod cli;
pub mod destinations;
pub mod event_broker;
pub mod hana_cli;
pub mod jq;
pub mod kyma;
pub mod mta;
pub mod security;
pub mod topology;

pub use approuter::{
    AppRouterEvalResult, RouteMatchStep, XsAppDoc, XsAppLogout, XsAppRoute, XsAppScope,
    XsAppScopeValue, evaluate_route, evaluate_route_with_topology, parse_and_validate_xs_app,
};
pub use cis_api::{
    CisHttpResponse, directory_to_cis_json, exec_curl_cli, handle_cis_request,
    subaccount_to_cis_json,
};
pub use cli::{
    CliCommandResult, CliOutputLine, CliSessionResult, MAX_CLI_HISTORY_REPLAY, MAX_CLI_STEPS,
    PlatformCliSession, complete_command, execute_cli_commands, run_cli_session, split_shell_args,
};
pub use destinations::{
    DestinationResolution, merge_workspace_destinations, resolve_destination,
    resolve_destination_in_list,
};
pub use event_broker::{
    EventBroker, EventDelivery, EventSubscription, default_event_broker, exec_aem_cli,
};
pub use hana_cli::{exec_hana_cli, exec_hana_cli_with_files};
pub use jq::{
    MAX_JQ_DEPTH, MAX_JQ_OUTPUT_BYTES, eval_jq, format_jq_output, run_jq_cli, run_jq_cli_with_files,
};
pub use kyma::exec_kubectl_cli;
pub use mta::{
    MtaDocument, MtaGraph, MtaGraphEdge, MtaGraphNode, MtaModule, MtaProvides, MtaRequires,
    MtaResource, parse_and_analyze_mta, simulate_mta_deploy,
};
pub use security::{
    SimulatedJwt, XsOAuth2Config, XsRoleCollection, XsRoleTemplate, XsScope, XsSecurityDoc,
    mint_simulated_jwt, parse_and_validate_xs_security, resolve_xsappname,
};
pub use topology::{
    AuditLogEntry, CfApp, CfOrg, CfRoute, CfServiceBinding, CfServiceInstance, CfServiceKey,
    CfSpace, CliTargetState, CloudConnectorMapping, CredStoreEntry, DestinationEntry, Directory,
    Entitlement, EventMeshTopic, GlobalAccount, KymaApiRule, KymaDeployment, KymaNamespace,
    KymaService, KymaServiceBinding, PlatformTopology, RoleCollectionRecord, Subaccount,
    default_topology, deterministic_uuid, service_display_name,
};

use sap_playground_core::diagnostics::ConsoleBuffer;
use sap_playground_core::{
    ConsoleEntry, ConsoleLevel, DiagnosticSeverity, PlaygroundDiagnostic, RuntimeContext,
    WorkspaceFile, validate_workspace,
};
use serde::{Deserialize, Serialize};

/// Optional AppRouter request to trace during a platform simulation run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteEvalInput {
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub persona: Option<String>,
    #[serde(default)]
    pub user: Option<String>,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
}

/// Complete request payload for running the SAP Business AI Platform simulator.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformSimRequest {
    #[serde(default)]
    pub files: Vec<WorkspaceFile>,
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(default)]
    pub route_req: Option<RouteEvalInput>,
    #[serde(default)]
    pub context: RuntimeContext,
}

/// Complete serializable output of a SAP Business AI Platform simulation run.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformSimResult {
    pub ok: bool,
    pub topology: PlatformTopology,
    pub vcap_services: serde_json::Value,
    pub vcap_application: serde_json::Value,
    pub console: Vec<ConsoleEntry>,
    pub command_results: Vec<CliCommandResult>,
    pub diagnostics: Vec<PlaygroundDiagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mta_graph: Option<MtaGraph>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simulated_jwt: Option<SimulatedJwt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_eval: Option<AppRouterEvalResult>,
}

/// Executes a full stateless simulation of SAP Business AI Platform descriptors,
/// CLI commands, OAuth 2.0 JWT minting, and Application Router route evaluation.
pub fn run_platform_sim(
    files: &[WorkspaceFile],
    commands: &[String],
    route_req: Option<RouteEvalInput>,
    ctx: &RuntimeContext,
) -> PlatformSimResult {
    let mut topology = default_topology();
    topology.target.user = ctx.effective_user().to_owned();
    let mut console = ConsoleBuffer::default();
    let mut diagnostics = Vec::new();

    if let Err(err) = validate_workspace(files) {
        let msg = err.to_string();
        console.push(ConsoleLevel::Error, &msg);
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
        let vcap_services = topology.generate_vcap_services(None);
        let vcap_application = topology.generate_vcap_application(None);
        return PlatformSimResult {
            ok: false,
            topology,
            vcap_services,
            vcap_application,
            console: console.into_entries(),
            command_results: Vec::new(),
            diagnostics,
            mta_graph: None,
            simulated_jwt: None,
            route_eval: None,
        };
    }

    // 1. Merge optional destinations.json
    merge_workspace_destinations(files, &mut topology, &mut diagnostics);

    // 2. Parse & validate xs-security.json
    let xs_security_doc = find_file(files, "xs-security.json").and_then(|file| {
        let (doc, diags) = parse_and_validate_xs_security(&file.name, &file.content);
        diagnostics.extend(diags);
        doc
    });

    // 3. Parse & analyze mta.yaml
    let mut mta_doc: Option<MtaDocument> = None;
    let mut mta_graph: Option<MtaGraph> = None;
    if let Some(file) = find_file(files, "mta.yaml").or_else(|| find_file(files, "mta.yml")) {
        let (doc, graph) = parse_and_analyze_mta(&file.name, &file.content);
        diagnostics.extend(graph.diagnostics.clone());
        mta_doc = doc;
        mta_graph = Some(graph);
    }

    // 4. Execute btp / cf / mbt CLI commands
    let command_results = execute_cli_commands(
        commands,
        files,
        &mut topology,
        mta_doc.as_ref(),
        &mut console,
        &mut diagnostics,
    );

    // 5. Parse & validate xs-app.json against updated topology destinations
    let xs_app_doc = find_file(files, "xs-app.json").and_then(|file| {
        let (doc, diags) =
            parse_and_validate_xs_app(&file.name, &file.content, &topology.destinations);
        diagnostics.extend(diags);
        doc
    });

    // 6. Mint simulated OAuth 2.0 JWT
    let (persona, user, extra_roles, extra_scopes) = if let Some(ref req) = route_req {
        let p = req
            .persona
            .clone()
            .unwrap_or_else(|| infer_persona_from_context(ctx));
        let u = req.user.clone().or_else(|| ctx.user.clone());
        let mut r = ctx.roles.clone();
        r.extend(req.roles.clone());
        let mut s = ctx.scopes.clone();
        s.extend(req.scopes.clone());
        (p, u, r, s)
    } else {
        (
            infer_persona_from_context(ctx),
            ctx.user.clone(),
            ctx.roles.clone(),
            ctx.scopes.clone(),
        )
    };

    let simulated_jwt = if xs_security_doc.is_some() || route_req.is_some() {
        Some(mint_simulated_jwt(
            xs_security_doc.as_ref(),
            &persona,
            user.as_deref(),
            &extra_roles,
            &extra_scopes,
        ))
    } else {
        None
    };

    // 7. Evaluate AppRouter route if requested
    let route_eval = match (&route_req, &xs_app_doc) {
        (Some(req), Some(doc)) => Some(evaluate_route_with_topology(
            doc,
            &req.method,
            &req.path,
            simulated_jwt.as_ref(),
            &topology,
        )),
        (Some(req), None) => {
            let msg = format!(
                "Cannot evaluate route '{} {}': no valid xs-app.json found in workspace.",
                req.method, req.path
            );
            console.push(ConsoleLevel::Warn, &msg);
            diagnostics.push(PlaygroundDiagnostic {
                code: "APPROUTER008".to_owned(),
                severity: DiagnosticSeverity::Warning,
                message: msg,
                file: "xs-app.json".to_owned(),
                line: 1,
                column: 1,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
            None
        }
        _ => None,
    };

    let vcap_services = topology.generate_vcap_services(None);
    let vcap_application = topology.generate_vcap_application(None);

    let has_error_diag = diagnostics
        .iter()
        .any(|d| d.severity == DiagnosticSeverity::Error);
    let all_cmds_ok = command_results.iter().all(|r| r.exit_code == 0);

    PlatformSimResult {
        ok: !has_error_diag && all_cmds_ok,
        topology,
        vcap_services,
        vcap_application,
        console: console.into_entries(),
        command_results,
        diagnostics,
        mta_graph,
        simulated_jwt,
        route_eval,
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

fn infer_persona_from_context(ctx: &RuntimeContext) -> String {
    if ctx
        .user
        .as_deref()
        .is_some_and(|u| u.eq_ignore_ascii_case("anonymous"))
    {
        return "anonymous".to_owned();
    }
    if ctx
        .roles
        .iter()
        .any(|r| r.to_ascii_lowercase().contains("admin"))
    {
        return "admin".to_owned();
    }
    if ctx
        .roles
        .iter()
        .any(|r| r.to_ascii_lowercase().contains("view"))
    {
        return "viewer".to_owned();
    }
    "developer".to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_btp_and_cf_mutate_topology_and_flag_deprecated_v8_flags() {
        let commands = vec![
            "# Setup subaccount and entitlements".to_owned(),
            "btp login --user alice@sap.example".to_owned(),
            "btp create accounts/subaccount --display-name \"AI Lab\" --region us10 --subdomain ai-lab-us10".to_owned(),
            "btp assign accounts/entitlement --to-subaccount ai-lab --for-service postgresql-db --plan development --amount 2".to_owned(),
            "btp list accounts/subaccount".to_owned(),
            "cf create-service postgresql-db development orders-pg".to_owned(),
            "cf push orders-api -m 512M --hostname orders-legacy --no-route".to_owned(),
            "cf bind-service orders-api orders-pg".to_owned(),
            "cf env orders-api".to_owned(),
            "cf restart orders-api".to_owned(),
        ];

        let result = run_platform_sim(&[], &commands, None, &RuntimeContext::default());
        assert!(result.ok, "commands should succeed with warnings only");

        // Subaccount & entitlement created
        let ai_lab = result
            .topology
            .subaccounts
            .iter()
            .find(|s| s.id == "ai-lab")
            .expect("ai-lab subaccount should exist");
        assert_eq!(ai_lab.region, "us10");
        assert!(ai_lab.entitlements.iter().any(|e| {
            e.service_name == "postgresql-db"
                && e.service_display_name == "PostgreSQL service on SAP platform"
                && e.assigned == 2
        }));

        // App & service bound in active space + live VCAP_SERVICES
        let vcap = result.topology.generate_vcap_services(Some("orders-api"));
        let pg_list = vcap
            .get("postgresql-db")
            .and_then(|v| v.as_array())
            .expect("postgresql-db binding must appear in VCAP_SERVICES");
        assert_eq!(pg_list.len(), 1);
        assert_eq!(pg_list[0]["name"], "orders-pg");
        let pg_user = pg_list[0]["credentials"]["username"]
            .as_str()
            .unwrap_or_default();
        assert!(pg_user.starts_with("simulated-sandbox-"));

        // Deprecated cf v8 flags flagged with QuickFix
        let deprecated_codes: Vec<&str> =
            result.diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(deprecated_codes.contains(&"CF_V8_DEPRECATED_HOSTNAME"));
        assert!(deprecated_codes.contains(&"CF_V8_DEPRECATED_NO_ROUTE"));
        assert!(
            result
                .diagnostics
                .iter()
                .filter(|d| d.code.starts_with("CF_V8_DEPRECATED"))
                .all(|d| d.quick_fix.is_some())
        );
    }

    #[test]
    fn xs_security_validation_and_persona_jwt_minting() {
        let invalid_sec = r#"{
            "tenant-mode": "invalid-mode",
            "scopes": [
                { "name": "$XSAPPNAME.Read", "description": "Read access" }
            ],
            "role-templates": [
                {
                    "name": "Admin",
                    "scope-references": ["$XSAPPNAME.Read", "$XSAPPNAME.GhostScope"]
                }
            ],
            "oauth2-configuration": {
                "redirect-uris": ["https://*"]
            }
        }"#;

        let (doc, diags) = parse_and_validate_xs_security("xs-security.json", invalid_sec);
        assert!(doc.is_some());
        let codes: Vec<&str> = diags.iter().map(|d| d.code.as_str()).collect();
        assert!(codes.contains(&"XSUAA002"), "should flag missing xsappname");
        assert!(
            codes.contains(&"XSUAA003"),
            "should flag invalid tenant-mode"
        );
        assert!(codes.contains(&"XSUAA006"), "should flag undefined scope");
        assert!(
            codes.contains(&"XSUAA008"),
            "should flag overly broad redirect-uris"
        );

        let valid_sec = r#"{
            "xsappname": "bookshop-app",
            "tenant-mode": "dedicated",
            "scopes": [
                { "name": "$XSAPPNAME.Viewer", "description": "Read catalog" },
                { "name": "$XSAPPNAME.Admin", "description": "Manage catalog" }
            ],
            "role-templates": [
                { "name": "Viewer", "scope-references": ["$XSAPPNAME.Viewer"] },
                { "name": "Admin", "scope-references": ["$XSAPPNAME.Viewer", "$XSAPPNAME.Admin"] }
            ],
            "oauth2-configuration": {
                "redirect-uris": ["https://*.cfapps.eu10.hana.ondemand.com/**"]
            }
        }"#;

        let (valid_doc, valid_diags) =
            parse_and_validate_xs_security("xs-security.json", valid_sec);
        assert!(
            valid_diags.is_empty(),
            "valid descriptor should have 0 diagnostics: {valid_diags:?}"
        );
        let valid_doc = valid_doc.unwrap();

        let admin_jwt = mint_simulated_jwt(Some(&valid_doc), "admin", None, &[], &[]);
        assert!(!admin_jwt.anonymous);
        assert_eq!(admin_jwt.token.split('.').count(), 3);
        assert_eq!(admin_jwt.header["alg"], "HS256-SIM");
        assert_eq!(
            admin_jwt.claims["iss"],
            "https://sandbox.authentication.sap.example/oauth/token"
        );
        assert!(admin_jwt.scopes.contains(&"bookshop-app.Admin".to_owned()));
        assert!(admin_jwt.scopes.contains(&"bookshop-app.Viewer".to_owned()));

        let viewer_jwt = mint_simulated_jwt(Some(&valid_doc), "viewer", None, &[], &[]);
        assert!(
            viewer_jwt
                .scopes
                .contains(&"bookshop-app.Viewer".to_owned())
        );
        assert!(!viewer_jwt.scopes.contains(&"bookshop-app.Admin".to_owned()));

        let anon_jwt = mint_simulated_jwt(Some(&valid_doc), "anonymous", None, &[], &[]);
        assert!(anon_jwt.anonymous);
        assert!(anon_jwt.scopes.is_empty());
    }

    #[test]
    fn approuter_route_matching_rewriting_401_403_and_200() {
        let topology = default_topology();
        let xs_app_json = r#"{
            "welcomeFile": "/index.html",
            "authenticationMethod": "route",
            "routes": [
                {
                    "source": "^/public/(.*)$",
                    "target": "/static/$1",
                    "localDir": "resources",
                    "authenticationType": "none"
                },
                {
                    "source": "^/api/v([0-9]+)/books/(.*)$",
                    "target": "/odata/v$1/catalog/Books($2)",
                    "destination": "cap-bookshop",
                    "authenticationType": "xsuaa",
                    "scope": {
                        "GET": ["$XSAPPNAME.Viewer", "$XSAPPNAME.Admin"],
                        "POST": "$XSAPPNAME.Admin"
                    }
                }
            ]
        }"#;

        let (xs_app, diags) =
            parse_and_validate_xs_app("xs-app.json", xs_app_json, &topology.destinations);
        assert!(diags.is_empty(), "expected clean xs-app.json: {diags:?}");
        let xs_app = xs_app.unwrap();

        let sec_doc = XsSecurityDoc {
            xsappname: Some("bookshop-app".to_owned()),
            tenant_mode: Some("dedicated".to_owned()),
            scopes: vec![
                XsScope {
                    name: "$XSAPPNAME.Viewer".to_owned(),
                    ..Default::default()
                },
                XsScope {
                    name: "$XSAPPNAME.Admin".to_owned(),
                    ..Default::default()
                },
            ],
            role_templates: vec![
                XsRoleTemplate {
                    name: "Viewer".to_owned(),
                    scope_references: vec!["$XSAPPNAME.Viewer".to_owned()],
                    ..Default::default()
                },
                XsRoleTemplate {
                    name: "Admin".to_owned(),
                    scope_references: vec![
                        "$XSAPPNAME.Viewer".to_owned(),
                        "$XSAPPNAME.Admin".to_owned(),
                    ],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let anon = mint_simulated_jwt(Some(&sec_doc), "anonymous", None, &[], &[]);
        let viewer = mint_simulated_jwt(Some(&sec_doc), "viewer", None, &[], &[]);
        let admin = mint_simulated_jwt(Some(&sec_doc), "admin", None, &[], &[]);

        // 1. Public route -> 200 even when anonymous, with capture rewriting
        let res_public = evaluate_route(
            &xs_app,
            "GET",
            "/public/logo.svg",
            Some(&anon),
            &topology.destinations,
        );
        assert_eq!(res_public.status, 200);
        assert_eq!(
            res_public.rewritten_target.as_deref(),
            Some("/static/logo.svg")
        );
        assert_eq!(res_public.local_dir.as_deref(), Some("resources"));

        // 2. Protected route with anonymous caller -> 401 Unauthorized
        let res_401 = evaluate_route(
            &xs_app,
            "GET",
            "/api/v4/books/42",
            Some(&anon),
            &topology.destinations,
        );
        assert_eq!(res_401.status, 401);
        assert_eq!(res_401.decision, "401 Unauthorized");
        assert_eq!(
            res_401.rewritten_target.as_deref(),
            Some("/odata/v4/catalog/Books(42)")
        );

        // 3. POST by viewer lacking Admin scope -> 403 Forbidden
        let res_403 = evaluate_route(
            &xs_app,
            "POST",
            "/api/v4/books/42",
            Some(&viewer),
            &topology.destinations,
        );
        assert_eq!(res_403.status, 403);
        assert_eq!(res_403.decision, "403 Forbidden");
        assert_eq!(
            res_403.missing_scopes,
            vec!["bookshop-app.Admin".to_owned()]
        );

        // 4. POST by admin -> 200 Forward with capture rewriting & destination resolution
        let res_200 = evaluate_route(
            &xs_app,
            "POST",
            "/api/v4/books/42",
            Some(&admin),
            &topology.destinations,
        );
        assert_eq!(res_200.status, 200);
        assert_eq!(res_200.decision, "200 Forward");
        assert_eq!(
            res_200.rewritten_target.as_deref(),
            Some("/odata/v4/catalog/Books(42)")
        );
        assert_eq!(res_200.destination_name.as_deref(), Some("cap-bookshop"));
        assert!(
            res_200
                .resolved_destination
                .as_ref()
                .is_some_and(|d| d.found)
        );

        // 5. Unknown path -> 404 No Matching Route
        let res_404 = evaluate_route(
            &xs_app,
            "GET",
            "/unknown/path",
            Some(&admin),
            &topology.destinations,
        );
        assert_eq!(res_404.status, 404);
    }

    #[test]
    fn mta_lint_broken_requires_cycle_detection_and_deploy() {
        // Broken requires + circular dependency + deprecated buildpack
        let bad_mta = r#"
_schema-version: "3.3.0"
ID: broken-app
version: 1.0.0
modules:
  - name: mod-a
    type: java
    parameters:
      buildpack: sap_java_buildpack
    provides:
      - name: api-a
    requires:
      - name: api-b
      - name: nonexistent-db
  - name: mod-b
    type: nodejs
    provides:
      - name: api-b
    requires:
      - name: api-a
"#;
        let (_, bad_graph) = parse_and_analyze_mta("mta.yaml", bad_mta);
        assert!(bad_graph.has_cycle, "should detect circular dependency");
        let codes: Vec<&str> = bad_graph
            .diagnostics
            .iter()
            .map(|d| d.code.as_str())
            .collect();
        assert!(codes.contains(&"MTA006"), "should flag broken requires");
        assert!(
            codes.contains(&"MTA008"),
            "should flag deprecated buildpack"
        );
        assert!(codes.contains(&"MTA009"), "should flag circular dependency");

        // Valid MTA -> topological order + simulated cf deploy
        let good_mta = r#"
_schema-version: "3.3.0"
ID: sales-order-mta
version: 1.2.0
modules:
  - name: sales-approuter
    type: approuter.nodejs
    path: router
    build-parameters:
      builder: npm
    requires:
      - name: sales-xsuaa
      - name: sales-srv-api
        group: destinations
        properties:
          name: sales-backend
  - name: sales-srv
    type: nodejs
    path: srv
    build-parameters:
      builder: npm-ci
    parameters:
      memory: 512M
    provides:
      - name: sales-srv-api
    requires:
      - name: sales-db
      - name: sales-xsuaa
resources:
  - name: sales-db
    type: com.sap.xs.hdi-container
    parameters:
      service: hana
      service-plan: hdi-shared
  - name: sales-xsuaa
    type: org.cloudfoundry.managed-service
    parameters:
      service: xsuaa
      service-plan: application
"#;
        let files = vec![WorkspaceFile {
            name: "mta.yaml".to_owned(),
            lang: Some("yaml".to_owned()),
            content: good_mta.to_owned(),
        }];
        let commands = vec![
            "mbt build".to_owned(),
            "cf deploy mta_archives/sales-order-mta_1.2.0.mtar".to_owned(),
        ];

        let sim = run_platform_sim(&files, &commands, None, &RuntimeContext::default());
        assert!(
            sim.ok,
            "valid MTA build + deploy should succeed: {:?}",
            sim.diagnostics
        );

        let graph = sim.mta_graph.expect("mta_graph should be populated");
        assert!(!graph.has_cycle);
        let pos = |name: &str| {
            graph
                .deploy_order
                .iter()
                .position(|n| n == name)
                .unwrap_or(usize::MAX)
        };
        assert!(pos("sales-db") < pos("sales-srv"));
        assert!(pos("sales-xsuaa") < pos("sales-srv"));
        assert!(pos("sales-srv") < pos("sales-approuter"));

        // Verify simulated deploy created services, apps, bindings, audit log & event mesh topic
        let space = sim.topology.active_space().expect("active space");
        assert!(space.service_instances.iter().any(|s| s.name == "sales-db"));
        assert!(space.apps.iter().any(|a| a.name == "sales-srv"));
        assert!(space.apps.iter().any(|a| a.name == "sales-approuter"));
        assert!(
            space
                .service_bindings
                .iter()
                .any(|b| b.app_name == "sales-srv" && b.service_instance == "sales-db")
        );
        assert!(
            sim.topology
                .audit_log
                .iter()
                .any(|a| a.action == "mta.deploy" && a.target == "sales-order-mta")
        );
        assert!(
            sim.topology
                .event_mesh_topics
                .iter()
                .any(|t| t.topic == "sap/platform/mta/deployed/v1")
        );
    }

    #[test]
    fn onpremise_cloud_connector_destination_resolution_and_merge() {
        let mut topology = default_topology();
        let res = resolve_destination(&topology, "s4-onprem-cloud-connector");
        assert!(res.found);
        assert_eq!(res.proxy_type.as_deref(), Some("OnPremise"));
        assert!(res.cloud_connector_matched);
        assert_eq!(
            res.resolved_internal_url.as_deref(),
            Some("https://s4prod.corp.internal:44300")
        );
        assert!(
            res.auth_strategy_trace
                .iter()
                .any(|t| t.contains("PrincipalPropagation"))
        );

        // Merge custom destinations.json with SAP export capitalization
        let files = vec![WorkspaceFile {
            name: "destinations.json".to_owned(),
            lang: Some("json".to_owned()),
            content: r#"[
                {
                    "Name": "erp-custom-onprem",
                    "URL": "http://s4hana.virtual:44300/sap/opu/odata4",
                    "ProxyType": "OnPremise",
                    "Authentication": "BasicAuthentication",
                    "CloudConnectorLocationId": "EU_HQ"
                }
            ]"#
            .to_owned(),
        }];
        let mut diags = Vec::new();
        merge_workspace_destinations(&files, &mut topology, &mut diags);
        assert!(diags.is_empty());

        let custom = resolve_destination(&topology, "erp-custom-onprem");
        assert!(custom.found);
        assert!(custom.cloud_connector_matched);
        assert_eq!(
            custom.resolved_internal_url.as_deref(),
            Some("https://s4prod.corp.internal:44300/sap/opu/odata4")
        );
    }

    #[test]
    fn branding_rules_never_emit_btp_in_display_copy() {
        let sim = run_platform_sim(
            &[],
            &[
                "btp --help".to_owned(),
                "cf --help".to_owned(),
                "btp target".to_owned(),
                "cf target".to_owned(),
            ],
            None,
            &RuntimeContext::default(),
        );
        for entry in &sim.console {
            assert!(
                !entry.text.contains("BTP"),
                "Display copy must use 'SAP Business AI Platform', never 'BTP': {}",
                entry.text
            );
        }
    }

    #[test]
    fn shell_arg_splitting_and_full_cli_lifecycle() {
        let args = split_shell_args(
            r#"btp create accounts/subaccount --display-name "My \"Sandbox\" Lab" --region 'eu10' # comment"#,
        );
        assert_eq!(
            args,
            vec![
                "btp",
                "create",
                "accounts/subaccount",
                "--display-name",
                r#"My "Sandbox" Lab"#,
                "--region",
                "eu10",
            ]
        );

        let commands = vec![
            "btp get accounts/global-account\nbtp list accounts/entitlement\nbtp create services/instance --name obj-store-1 --offering-name objectstore --plan-name standard\nbtp list services/instance".to_owned(),
            "cf login -u dev@sap.example -o sap-dev-org -s dev".to_owned(),
            "cf push worker-app --no-hostname".to_owned(),
            "cf bind-service worker-app obj-store-1".to_owned(),
            "cf routes".to_owned(),
            "cf logs worker-app --recent".to_owned(),
            "cf unbind-service worker-app obj-store-1".to_owned(),
            "cf delete-service obj-store-1 -f".to_owned(),
        ];

        let sim = run_platform_sim(&[], &commands, None, &RuntimeContext::default());
        assert!(sim.ok, "full lifecycle CLI commands should succeed");
        assert!(
            sim.diagnostics
                .iter()
                .any(|d| d.code == "CF_V8_DEPRECATED_NO_HOSTNAME")
        );
        let space = sim.topology.active_space().expect("active space");
        assert!(
            !space
                .service_instances
                .iter()
                .any(|s| s.name == "obj-store-1")
        );
        assert!(space.apps.iter().any(|a| a.name == "worker-app"));
    }

    #[test]
    fn end_to_end_approuter_onpremise_cloud_connector_and_invalid_regex_diag() {
        let files = vec![
            WorkspaceFile {
                name: "xs-security.json".to_owned(),
                lang: Some("json".to_owned()),
                content: r#"{
                    "xsappname": "erp-gateway",
                    "tenant-mode": "dedicated",
                    "scopes": [
                        { "name": "$XSAPPNAME.ErpRead", "description": "Read ERP OData" }
                    ],
                    "role-templates": [
                        { "name": "ErpViewer", "scope-references": ["$XSAPPNAME.ErpRead"] }
                    ]
                }"#
                .to_owned(),
            },
            WorkspaceFile {
                name: "xs-app.json".to_owned(),
                lang: Some("json".to_owned()),
                content: r#"{
                    "welcomeFile": "/erp/index.html",
                    "authenticationMethod": "route",
                    "routes": [
                        {
                            "source": "^/erp/(.*)$",
                            "target": "/sap/opu/odata4/$1",
                            "destination": "s4-onprem-cloud-connector",
                            "authenticationType": "xsuaa",
                            "scope": "$XSAPPNAME.ErpRead"
                        }
                    ]
                }"#
                .to_owned(),
            },
        ];

        let sim = run_platform_sim(
            &files,
            &[],
            Some(RouteEvalInput {
                method: "GET".to_owned(),
                path: "/erp/API_BUSINESS_PARTNER/A_BusinessPartner".to_owned(),
                persona: Some("ErpViewer".to_owned()),
                user: Some("erp.user@sap.example".to_owned()),
                roles: Vec::new(),
                scopes: Vec::new(),
            }),
            &RuntimeContext::default(),
        );
        assert!(sim.ok);
        let eval = sim.route_eval.expect("route_eval should be present");
        assert_eq!(eval.status, 200);
        assert_eq!(
            eval.rewritten_target.as_deref(),
            Some("/sap/opu/odata4/API_BUSINESS_PARTNER/A_BusinessPartner")
        );
        let dest = eval
            .resolved_destination
            .expect("resolved destination should be present");
        assert!(dest.cloud_connector_matched);
        assert_eq!(
            dest.resolved_internal_url.as_deref(),
            Some("https://s4prod.corp.internal:44300")
        );

        // Also validate invalid regex and unknown destination diagnostics
        let bad_xs_app = r#"{
            "routes": [
                {
                    "source": "^/broken([$",
                    "destination": "missing-dest"
                }
            ]
        }"#;
        let (_, bad_diags) =
            parse_and_validate_xs_app("xs-app.json", bad_xs_app, &sim.topology.destinations);
        let codes: Vec<&str> = bad_diags.iter().map(|d| d.code.as_str()).collect();
        assert!(codes.contains(&"APPROUTER002"));
        assert!(codes.contains(&"APPROUTER003"));
    }

    #[test]
    fn btp_format_json_piped_into_jq_filters_and_constructors() {
        let commands = vec![
            "btp create accounts/subaccount --display-name \"CodeJam EU\" --region eu10 --subdomain codejam-eu".to_owned(),
            "btp create accounts/subaccount --display-name \"CodeJam US\" --region us10 --subdomain codejam-us".to_owned(),
            "btp --format json list accounts/subaccount | jq -r '.subaccounts[] | .displayName'".to_owned(),
            "btp --format json list accounts/subaccount | jq '[.subaccounts[] | select(.region == \"eu10\") | {id: .guid, name: .displayName}]'".to_owned(),
            "btp --format json list accounts/subaccount | jq '.subaccounts | length'".to_owned(),
            "btp --format json list accounts/subaccount | jq -r '.subaccounts[-1].region'".to_owned(),
            "btp --format json list accounts/subaccount | jq '.subaccounts | map(.region) | first'".to_owned(),
            "btp --format json list accounts/subaccount | jq '.subaccounts | map(.region) | last'".to_owned(),
            "btp --format json list accounts/entitlement | jq '.entitledServices | length'".to_owned(),
        ];

        let sim = run_platform_sim(&[], &commands, None, &RuntimeContext::default());
        assert!(sim.ok, "btp --format json | jq pipelines should succeed");

        assert_eq!(
            sim.command_results[2].output,
            vec!["Developer Sandbox (EU10)", "CodeJam EU", "CodeJam US"]
        );

        let constructed: serde_json::Value =
            serde_json::from_str(&sim.command_results[3].output.join("\n"))
                .expect("constructed JSON array");
        let arr = constructed.as_array().expect("array");
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["name"], "Developer Sandbox (EU10)");
        assert_eq!(arr[1]["name"], "CodeJam EU");
        assert!(arr[0]["id"].as_str().is_some_and(|s| s.len() == 36));

        assert_eq!(sim.command_results[4].output, vec!["3"]);
        assert_eq!(sim.command_results[5].output, vec!["us10"]);
        assert_eq!(sim.command_results[6].output, vec!["\"eu10\""]);
        assert_eq!(sim.command_results[7].output, vec!["\"us10\""]);
        let ent_len: usize = sim.command_results[8].output[0].parse().unwrap();
        assert!(ent_len >= 10);

        // Direct jq builtins: keys, values, type, select(!=), .[0]
        let sample = serde_json::json!({
            "items": [
                {"name": "a", "state": "OK"},
                {"name": "b", "state": "ERROR"}
            ]
        });
        assert_eq!(
            eval_jq(".items[] | select(.state != \"ERROR\") | .name", &sample).unwrap(),
            vec![serde_json::json!("a")]
        );
        assert_eq!(
            eval_jq(".items[0] | keys", &sample).unwrap(),
            vec![serde_json::json!(["name", "state"])]
        );
        assert_eq!(
            eval_jq(".items | type", &sample).unwrap(),
            vec![serde_json::json!("array")]
        );
        assert_eq!(
            eval_jq("{\"x\": 1, \"y\": 2} | values | length", &sample).unwrap(),
            vec![serde_json::json!(2)]
        );
    }

    #[test]
    fn cis_rest_api_curl_post_jq_guid_and_delete_lifecycle() {
        let mut session = PlatformCliSession::new(&[], &RuntimeContext::default());

        // Mint CIS OAuth token
        let (ok_tok, tok_lines) = session.exec(
            "curl -s -X POST https://accounts-service.cfapps.eu10.hana.ondemand.com/oauth/token | jq -r '.token_type'",
        );
        assert!(ok_tok);
        assert_eq!(tok_lines.last().unwrap().text, "bearer");

        // GET globalAccount & entitlements
        let (ok_ga, ga_lines) = session.exec(
            "curl -s https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/globalAccount | jq -r '.guid'",
        );
        assert!(ok_ga);
        assert_eq!(ga_lines.last().unwrap().text, "sap-dev-global");

        let (ok_ent, ent_lines) = session.exec(
            "curl -s https://entitlements-service.cfapps.eu10.hana.ondemand.com/entitlements/v1/assignments | jq '.entitledServices | length'",
        );
        assert!(ok_ent);
        let ent_count: usize = ent_lines.last().unwrap().text.parse().unwrap();
        assert!(ent_count >= 10);

        // POST new subaccount and extract generated GUID with jq
        let (ok_post, post_lines) = session.exec(
            r#"curl -s -X POST https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/subaccounts -H "Content-Type: application/json" -d '{"displayName":"CIS API Lab","region":"eu10","subdomain":"cis-api-lab"}' | jq -r '.guid'"#,
        );
        assert!(ok_post, "POST subaccount should succeed: {post_lines:?}");
        let created_guid = post_lines.last().unwrap().text.clone();
        assert_eq!(created_guid.len(), 36);
        assert!(
            session
                .topology
                .subaccounts
                .iter()
                .any(|s| s.guid() == created_guid && s.display_name == "CIS API Lab")
        );

        // GET by GUID
        let (ok_get, get_lines) = session.exec(&format!(
            "curl -s https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/subaccounts/{created_guid} | jq -r '.displayName'"
        ));
        assert!(ok_get);
        assert_eq!(get_lines.last().unwrap().text, "CIS API Lab");

        // DELETE by GUID
        let (ok_del, del_lines) = session.exec(&format!(
            "curl -s -X DELETE https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/subaccounts/{created_guid} | jq -r '.state'"
        ));
        assert!(ok_del, "DELETE subaccount should succeed: {del_lines:?}");
        assert_eq!(del_lines.last().unwrap().text, "DELETED");
        assert!(
            !session
                .topology
                .subaccounts
                .iter()
                .any(|s| s.guid() == created_guid)
        );
    }

    #[test]
    fn kyma_kubectl_apply_multidoc_get_json_describe_logs_and_delete() {
        let kyma_yaml = r#"
apiVersion: apps/v1
kind: Deployment
metadata:
  name: kyma-agent
  namespace: ai-agents
spec:
  replicas: 2
  template:
    spec:
      containers:
        - name: kyma-agent
          image: ghcr.io/sap-samples/kyma-agent:v0.2
---
apiVersion: v1
kind: Service
metadata:
  name: kyma-agent
  namespace: ai-agents
spec:
  type: ClusterIP
  selector:
    app: kyma-agent
  ports:
    - port: 8080
      targetPort: 8080
---
apiVersion: gateway.kyma-project.io/v1beta1
kind: APIRule
metadata:
  name: kyma-agent-api
  namespace: ai-agents
spec:
  gateway: kyma-system/kyma-gateway
  host: kyma-agent
  service:
    name: kyma-agent
    port: 8080
  rules:
    - path: /.*
      methods: ["GET", "POST"]
      accessStrategies:
        - handler: jwt
---
apiVersion: services.cloud.sap.com/v1
kind: ServiceBinding
metadata:
  name: kyma-agent-xsuaa
  namespace: ai-agents
spec:
  serviceInstanceName: bookshop-xsuaa
  secretName: kyma-agent-xsuaa-secret
"#;
        let files = vec![WorkspaceFile {
            name: "kyma-agent.yaml".to_owned(),
            lang: Some("yaml".to_owned()),
            content: kyma_yaml.to_owned(),
        }];

        let commands = vec![
            "kubectl apply -f kyma-agent.yaml".to_owned(),
            "kubectl get deployments,apirules -n ai-agents -o json".to_owned(),
            "kubectl get pods -n ai-agents".to_owned(),
            "kubectl describe apirule kyma-agent-api -n ai-agents".to_owned(),
            "kubectl logs deployment/kyma-agent -n ai-agents".to_owned(),
            "kubectl delete apirule kyma-agent-api -n ai-agents".to_owned(),
        ];

        let sim = run_platform_sim(&files, &commands, None, &RuntimeContext::default());
        assert!(
            sim.ok,
            "kubectl lifecycle should succeed: {:?}",
            sim.command_results
        );

        let list_json: serde_json::Value =
            serde_json::from_str(&sim.command_results[1].output.join("\n"))
                .expect("kubectl -o json list");
        let items = list_json["items"].as_array().expect("items array");
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["kind"], "Deployment");
        assert_eq!(items[0]["metadata"]["name"], "kyma-agent");
        assert_eq!(items[1]["kind"], "APIRule");
        assert_eq!(items[1]["metadata"]["name"], "kyma-agent-api");
        assert_eq!(
            items[1]["spec"]["host"],
            "kyma-agent.sandbox.kyma.ondemand.com"
        );

        // 2 replica pods rendered
        assert!(
            sim.command_results[2]
                .output
                .iter()
                .any(|l| l.contains("kyma-agent-7d9f8c6b5-1"))
        );
        // Describe & logs output
        assert!(
            sim.command_results[3]
                .output
                .iter()
                .any(|l| l.contains("kyma-agent.sandbox.kyma.ondemand.com"))
        );
        assert!(
            sim.command_results[4]
                .output
                .iter()
                .any(|l| l.contains("Kyma runtime on SAP platform"))
        );
        // APIRule deleted from topology
        let ns = sim
            .topology
            .active_subaccount()
            .unwrap()
            .kyma_namespaces
            .iter()
            .find(|n| n.name == "ai-agents")
            .expect("ai-agents namespace should exist");
        assert_eq!(ns.deployments.len(), 1);
        assert_eq!(ns.services.len(), 1);
        assert_eq!(ns.service_bindings.len(), 1);
        assert!(ns.api_rules.is_empty());
    }

    #[test]
    fn aem_event_broker_wildcard_subscriptions_and_cloudevent_delivery() {
        let mut session = PlatformCliSession::new(&[], &RuntimeContext::default());

        let (ok_sub, _) = session.exec("aem subscribe ai-q sap/s4/>");
        assert!(ok_sub);

        let (ok_pub1, pub1_lines) =
            session.exec(r#"aem publish sap/s4/order/created '{"orderId":42}'"#);
        assert!(ok_pub1, "publish should succeed: {pub1_lines:?}");
        // Single-level topic matches orders-q (`sap/s4/order/*`), ai-grounding-q (`sap/s4/>`), and ai-q (`sap/s4/>`)
        assert_eq!(session.broker.published_events.len(), 1);
        assert_eq!(session.broker.published_events[0].specversion, "1.0");
        assert_eq!(session.broker.published_events[0].data["orderId"], 42);
        let first_queues: Vec<&str> = session
            .broker
            .deliveries
            .iter()
            .map(|d| d.queue.as_str())
            .collect();
        assert_eq!(first_queues, vec!["orders-q", "ai-grounding-q", "ai-q"]);

        // Multi-level topic `sap/s4/order/created/v1` must match `>` queues ONLY (not `sap/s4/order/*`)
        let (ok_pub2, _) = session.exec(r#"aem publish sap/s4/order/created/v1 '{"orderId":43}'"#);
        assert!(ok_pub2);
        let second_queues: Vec<&str> = session
            .broker
            .deliveries
            .iter()
            .filter(|d| d.event_id == "evt-0002")
            .map(|d| d.queue.as_str())
            .collect();
        assert_eq!(second_queues, vec!["ai-grounding-q", "ai-q"]);

        // `aem queues --format json | jq` integration
        let (ok_q, q_lines) = session.exec("aem queues --format json | jq '.queues | length'");
        assert!(ok_q);
        assert_eq!(q_lines.last().unwrap().text, "3");
    }

    #[test]
    fn hana_cli_tables_inspect_table_and_query_simple() {
        let commands = vec![
            "hana-cli version".to_owned(),
            "hana-cli status".to_owned(),
            "hana-cli tables".to_owned(),
            "hana-cli inspectTable /DMO/FLIGHT".to_owned(),
            "hana-cli inspectTable SAP_DOCS_VECTORS --format json | jq -r '.columns[] | select(.columnName == \"EMBEDDING\") | .dataType'".to_owned(),
            "hana-cli querySimple \"SELECT CARRIER_ID, PRICE FROM /DMO/FLIGHT WHERE CARRIER_ID = 'LH' ORDER BY PRICE DESC\" --format json | jq '.[0].PRICE'".to_owned(),
        ];

        let sim = run_platform_sim(&[], &commands, None, &RuntimeContext::default());
        assert!(
            sim.ok,
            "hana-cli commands should succeed: {:?}",
            sim.command_results
        );

        assert!(
            sim.command_results[2]
                .output
                .iter()
                .any(|l| l.contains("/DMO/FLIGHT"))
        );
        assert!(
            sim.command_results[2]
                .output
                .iter()
                .any(|l| l.contains("SAP_DOCS_VECTORS"))
        );
        assert!(
            sim.command_results[2]
                .output
                .iter()
                .any(|l| l.contains("Books"))
        );
        assert!(
            sim.command_results[3]
                .output
                .iter()
                .any(|l| l.contains("CARRIER_ID") && l.contains("NVARCHAR"))
        );
        assert_eq!(sim.command_results[4].output, vec!["REAL_VECTOR(8)"]);
        assert_eq!(sim.command_results[5].output, vec!["745.0"]);
    }

    #[test]
    fn stateful_cli_session_replay_chaining_builtins_autocomplete_and_branding() {
        let files = vec![WorkspaceFile {
            name: "kyma-agent.yaml".to_owned(),
            lang: Some("yaml".to_owned()),
            content: "apiVersion: v1\nkind: Namespace\nmetadata:\n  name: demo-ns\n".to_owned(),
        }];

        let history = vec![
            "btp create accounts/subaccount --display-name \"Session Lab\" --region eu10 --subdomain session-lab && cf push session-api -m 256M".to_owned(),
            "aem subscribe ai-q sap/s4/> && aem publish sap/s4/order/created '{\"id\":99}'".to_owned(),
        ];

        let res = run_cli_session(
            &files,
            &history,
            Some("ls && pwd && echo $SUBACCOUNT && cat kyma-agent.yaml && env"),
            Some("cf env session"),
            &RuntimeContext::default(),
        );
        assert!(res.ok, "run_cli_session should succeed: {:?}", res.lines);
        assert_eq!(res.cwd, "/workspace");
        assert!(res.prompt.contains("/workspace$"));
        assert!(
            res.topology
                .subaccounts
                .iter()
                .any(|s| s.id == "session-lab")
        );
        assert!(
            res.topology
                .active_space()
                .unwrap()
                .apps
                .iter()
                .any(|a| a.name == "session-api")
        );
        assert_eq!(res.events.len(), 1);
        assert!(!res.audit_log.is_empty());
        assert!(res.lines.iter().any(|l| l.text == "kyma-agent.yaml"));
        assert!(res.lines.iter().any(|l| l.text == "/workspace"));
        assert!(
            res.lines
                .iter()
                .any(|l| l.text.starts_with("VCAP_SERVICES="))
        );

        // Tab auto-completion checks
        assert_eq!(res.completions, vec!["cf env session-api"]);
        assert!(
            complete_command("kubectl apply -f ky", &files, &res.topology)
                .contains(&"kubectl apply -f kyma-agent.yaml".to_owned())
        );
        assert!(
            complete_command("btp target --subaccount sess", &files, &res.topology)
                .contains(&"btp target --subaccount session-lab".to_owned())
        );
        assert!(
            complete_command("hana-cli inspectTable /DMO/F", &files, &res.topology)
                .contains(&"hana-cli inspectTable /DMO/FLIGHT".to_owned())
        );
        assert!(
            complete_command(
                "btp --format json list accounts/subaccount | j",
                &files,
                &res.topology
            )
            .contains(&"btp --format json list accounts/subaccount | jq".to_owned())
        );

        // Verify branding rule: zero "BTP" in any new CLI help/display output
        let help_sim = run_platform_sim(
            &files,
            &[
                "help".to_owned(),
                "btp --help".to_owned(),
                "cf --help".to_owned(),
                "curl --help".to_owned(),
                "jq --help".to_owned(),
                "kubectl --help".to_owned(),
                "hana-cli --help".to_owned(),
                "aem --help".to_owned(),
            ],
            None,
            &RuntimeContext::default(),
        );
        assert!(help_sim.ok);
        for entry in &help_sim.console {
            assert!(
                !entry.text.contains("BTP"),
                "Display copy must use 'SAP Business AI Platform', never 'BTP': {}",
                entry.text
            );
        }
    }

    #[test]
    fn p1_no_double_echo_in_run_cli_session() {
        let res = run_cli_session(
            &[],
            &[],
            Some("echo hello-world"),
            None,
            &RuntimeContext::default(),
        );
        assert!(res.ok);
        assert_eq!(
            res.lines.len(),
            1,
            "expected only command output: {:?}",
            res.lines
        );
        assert_eq!(res.lines[0].text, "hello-world");
        assert!(
            res.lines
                .iter()
                .all(|l| l.ansi_kind != "cmd" && !l.text.starts_with("$ ")),
            "run_cli_session must not double-echo '$ <cmd>': {:?}",
            res.lines
        );
    }

    #[test]
    fn p1_oversized_workspace_rejected_history_capped_and_jq_guards() {
        // 1. Oversized workspace must be rejected with ok: false + error line
        let huge_file = WorkspaceFile {
            name: "huge.json".to_owned(),
            lang: Some("json".to_owned()),
            content: "a".repeat(sap_playground_core::MAX_WORKSPACE_SOURCE_BYTES + 128),
        };
        let ws_res = run_cli_session(
            &[huge_file],
            &[],
            Some("ls"),
            None,
            &RuntimeContext::default(),
        );
        assert!(!ws_res.ok, "oversized workspace must fail validation");
        assert!(
            ws_res
                .lines
                .iter()
                .any(|l| l.ansi_kind == "error" && l.text.contains("SANDBOX_LIMIT_SIZE")),
            "expected SANDBOX_LIMIT_SIZE error line: {:?}",
            ws_res.lines
        );

        // 2. History replay capped at MAX_CLI_HISTORY_REPLAY (250)
        let mut history = Vec::new();
        for i in 0..300 {
            history.push(format!(
                "btp create accounts/directory --display-name \"Dir {i}\""
            ));
        }
        let hist_res = run_cli_session(
            &[],
            &history,
            Some("btp --format json list accounts/directory | jq '.directories | length'"),
            None,
            &RuntimeContext::default(),
        );
        assert!(
            hist_res.ok,
            "capped replay + command should succeed: {:?}",
            hist_res.lines
        );
        // 1 seeded directory + 250 replayed = 251 (NOT 301)
        assert_eq!(hist_res.lines.last().unwrap().text, "251");

        // 3. Step limit guard (MAX_CLI_STEPS = 500) blocks runaway command chains
        let giant_chain = vec!["echo x"; 520].join(" && ");
        let step_res = run_cli_session(
            &[],
            &[],
            Some(&giant_chain),
            None,
            &RuntimeContext::default(),
        );
        assert!(
            !step_res.ok,
            "runaway chain exceeding MAX_CLI_STEPS must fail"
        );
        assert!(
            step_res
                .lines
                .iter()
                .any(|l| l.text.contains("CLI step limit exceeded")),
            "expected step limit message: {:?}",
            step_res.lines
        );

        // 4. jq recursion depth guard (MAX_JQ_DEPTH = 32)
        let deep_filter = format!("{} . {}", "(".repeat(40), ")".repeat(40));
        let depth_err = eval_jq(&deep_filter, &serde_json::json!({"a": 1})).unwrap_err();
        assert!(
            depth_err.contains("depth"),
            "expected jq depth error, got: {depth_err}"
        );

        // 5. jq output size cap (MAX_JQ_OUTPUT_BYTES = 128 KiB)
        let big_str = "x".repeat(MAX_JQ_OUTPUT_BYTES + 2048);
        let big_json = serde_json::json!({ "blob": big_str }).to_string();
        let size_err = run_jq_cli(&["-r".to_owned(), ".blob".to_owned()], &big_json).unwrap_err();
        assert!(
            size_err.contains("output size limit"),
            "expected jq output size error, got: {size_err}"
        );
    }

    #[test]
    fn shell_redirection_vfs_and_jq_positional_file_arg() {
        let res = run_cli_session(
            &[],
            &[],
            Some(
                "btp --format json list accounts/available-region > regions.json 2>/dev/null # save regions\njq -r '.datacenters[0].region' regions.json",
            ),
            None,
            &RuntimeContext::default(),
        );
        assert!(
            res.ok,
            "redirection + jq file read should succeed: {:?}",
            res.lines
        );
        assert_eq!(res.lines.len(), 1);
        assert_eq!(res.lines[0].text, "eu10");

        // Also test >> append redirection and Unix text builtins (grep, sed, cut, head, tail, wc, tr)
        let mut session = PlatformCliSession::new(&[], &RuntimeContext::default());
        let (ok1, _) = session.exec("echo 'alpha:1' > notes.txt && echo 'beta:2' >> notes.txt && echo 'gamma:3' >> notes.txt");
        assert!(ok1);
        let (ok2, grep_lines) =
            session.exec("grep -i BETA notes.txt | sed 's/beta/BETA/g' | cut -d: -f1");
        assert!(ok2);
        assert_eq!(grep_lines[0].text, "BETA");
        let (ok3, wc_lines) = session
            .exec("cat notes.txt | head -n 2 | tail -n 1 | tr 'a-z' 'A-Z' && wc -l notes.txt");
        assert!(ok3);
        assert_eq!(wc_lines[0].text, "BETA:2");
        assert_eq!(wc_lines[1].text, "3");
    }

    #[test]
    fn shell_export_command_substitution_jwt_and_var_expansion() {
        let res = run_cli_session(
            &[],
            &[],
            Some(
                "export TOKEN=$(curl -s -X POST https://sandbox.authentication.eu10.hana.ondemand.com/oauth/token | jq -r '.access_token') && echo $TOKEN && echo ${TOKEN} | jwt | jq -r '.iss'",
            ),
            None,
            &RuntimeContext::default(),
        );
        assert!(
            res.ok,
            "export + $(...) + $TOKEN + jwt pipeline should succeed: {:?}",
            res.lines
        );
        assert_eq!(
            res.lines.len(),
            2,
            "expected token line + iss line: {:?}",
            res.lines
        );
        assert_eq!(
            res.lines[0].text.split('.').count(),
            3,
            "TOKEN should be a 3-part JWT"
        );
        assert_eq!(
            res.lines[1].text,
            "https://sandbox.authentication.sap.example/oauth/token"
        );
    }

    #[test]
    fn cf_service_key_lifecycle_and_jq_extraction() {
        let res = run_cli_session(
            &[],
            &[],
            Some(
                "cf create-service-key cis-inst cis-key && cf service-key cis-inst cis-key | jq -r '.endpoints.accounts_service_url'",
            ),
            None,
            &RuntimeContext::default(),
        );
        assert!(
            res.ok,
            "cf service-key pipeline should succeed: {:?}",
            res.lines
        );
        assert_eq!(
            res.lines.last().unwrap().text,
            "https://accounts-service.cfapps.eu10.hana.ondemand.com"
        );

        let space = res.topology.active_space().expect("active space");
        assert!(
            space
                .service_keys
                .iter()
                .any(|k| k.service_instance == "cis-inst" && k.key_name == "cis-key")
        );

        // Save key to VFS file and read with positional jq + list/delete key
        let mut session = PlatformCliSession::new(&[], &RuntimeContext::default());
        let (ok, lines) = session.exec(
            "cf create-service-key cis-inst cis-key && cf service-key cis-inst cis-key > sk.json && jq -r '.uaa.clientid' sk.json && cf service-keys cis-inst && cf delete-service-key cis-inst cis-key",
        );
        assert!(ok, "service key VFS + delete lifecycle failed: {lines:?}");
        assert!(lines.iter().any(|l| l.text == "sb-cis-sandbox"));
        assert!(
            session
                .topology
                .active_space()
                .unwrap()
                .service_keys
                .is_empty()
        );
    }

    #[test]
    fn btp_directories_security_services_aliases_and_cis_endpoints() {
        let mut session = PlatformCliSession::new(&[], &RuntimeContext::default());

        // Create directory, list/get, security/role-collection, services/offering, --subaccount trial
        let (ok_dir, dir_lines) =
            session.exec("btp create accounts/directory --display-name \"AI Labs\"");
        assert!(ok_dir, "create directory failed: {dir_lines:?}");
        assert!(
            session
                .topology
                .directories
                .iter()
                .any(|d| d.name == "AI Labs")
        );

        let (ok_rc, rc_lines) =
            session.exec("btp --format json list security/role-collection --subaccount trial | jq -r '.roleCollections[0].name'");
        assert!(ok_rc, "list security/role-collection failed: {rc_lines:?}");
        assert_eq!(rc_lines[0].text, "Subaccount Administrator");

        let (ok_off, off_lines) =
            session.exec("btp --format json list services/offering --subaccount dev-sandbox | jq '.offerings | length'");
        assert!(ok_off, "list services/offering failed: {off_lines:?}");
        let offering_count: usize = off_lines[0].text.parse().unwrap();
        assert!(offering_count >= 10);

        // Additional btp targets: environment-instance, subscription, security/role|user|trust, services/plan|binding, list --help, enable autocomplete
        for cmd in [
            "btp list accounts/environment-instance",
            "btp list accounts/subscription",
            "btp list accounts/directory",
            "btp get accounts/directory \"AI Labs\"",
            "btp list security/role",
            "btp list security/user",
            "btp list security/trust",
            "btp list services/plan",
            "btp list services/binding",
            "btp list --help",
            "btp enable autocomplete",
            "btp target --subaccount trial",
        ] {
            let (ok, lines) = session.exec(cmd);
            assert!(ok, "command '{cmd}' failed: {lines:?}");
            for l in &lines {
                assert!(
                    !l.text.contains("BTP"),
                    "Display output for '{cmd}' must never contain 'BTP': {}",
                    l.text
                );
            }
        }

        // Delete directory via btp CLI
        let (ok_del, _) = session.exec("btp delete accounts/directory \"AI Labs\"");
        assert!(ok_del);
        assert!(
            !session
                .topology
                .directories
                .iter()
                .any(|d| d.name == "AI Labs")
        );

        // CIS REST API: POST/GET/DELETE /accounts/v1/directories + GET /entitlements/v1/globalAccountAssignments
        let (ok_cis_post, cis_post_lines) = session.exec(
            r#"curl -s -X POST https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/directories -d '{"displayName":"CIS Dir"}' | jq -r '.guid'"#,
        );
        assert!(ok_cis_post, "POST directories failed: {cis_post_lines:?}");
        let dir_guid = cis_post_lines[0].text.clone();
        assert_eq!(dir_guid.len(), 36);

        let (ok_cis_get, cis_get_lines) = session.exec(&format!(
            "curl -s https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/directories/{dir_guid} | jq -r '.displayName'"
        ));
        assert!(ok_cis_get);
        assert_eq!(cis_get_lines[0].text, "CIS Dir");

        let (ok_cis_del, cis_del_lines) = session.exec(&format!(
            "curl -s -X DELETE https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/directories/{dir_guid} | jq -r '.state'"
        ));
        assert!(ok_cis_del);
        assert_eq!(cis_del_lines[0].text, "DELETED");

        let (ok_ga_ent, ga_ent_lines) = session.exec(
            "curl -s https://entitlements-service.cfapps.eu10.hana.ondemand.com/entitlements/v1/globalAccountAssignments | jq '.entitledServices | length'",
        );
        assert!(ok_ga_ent);
        let ga_ent_count: usize = ga_ent_lines[0].text.parse().unwrap();
        assert!(ga_ent_count >= 10);
    }

    #[test]
    fn hana_cli_extended_subcommands_and_inline_comments() {
        let mut session = PlatformCliSession::new(&[], &RuntimeContext::default());

        let (ok_s, s_lines) = session.exec("hana-cli schemas # list schemas");
        assert!(ok_s, "hana-cli schemas failed: {s_lines:?}");
        assert!(s_lines.iter().any(|l| l.text.contains("DMO_FLIGHT")));
        assert!(s_lines.iter().any(|l| l.text.contains("SIM_VECTOR_ENGINE")));

        let (ok_v, v_lines) =
            session.exec("hana-cli views --format json | jq -r '.views[0].viewName'");
        assert!(ok_v, "hana-cli views failed: {v_lines:?}");
        assert_eq!(v_lines[0].text, "ZI_FLIGHT_ANALYTICS");

        let (ok_hc, hc_lines) =
            session.exec("hana-cli healthCheck --format json | jq -r '.status'");
        assert!(ok_hc, "hana-cli healthCheck failed: {hc_lines:?}");
        assert_eq!(hc_lines[0].text, "HEALTHY");

        for cmd in [
            "hana-cli connect",
            "hana-cli connectViaServiceKey bookshop-hana",
            "hana-cli export /DMO/FLIGHT > flights.csv && head -n 2 flights.csv",
            "hana-cli import --table Books --file flights.csv",
        ] {
            let (ok, lines) = session.exec(cmd);
            assert!(ok, "command '{cmd}' failed: {lines:?}");
            for l in &lines {
                assert!(
                    !l.text.contains("BTP"),
                    "Display output for '{cmd}' must never contain 'BTP': {}",
                    l.text
                );
            }
        }
    }

    #[test]
    fn cf_hana_cloud_lifecycle_create_update_service_and_vcap() {
        let files = vec![WorkspaceFile {
            name: "hana-start.json".to_owned(),
            lang: Some("json".to_owned()),
            content: r#"{"data":{"serviceStopped":false}}"#.to_owned(),
        }];
        let mut session = PlatformCliSession::new(&files, &RuntimeContext::default());

        let (ok_hc, hc_lines) =
            session.exec("cf create-service hana-cloud hana my-hana-db");
        assert!(ok_hc, "create hana-cloud failed: {hc_lines:?}");
        let (ok_hdi, hdi_lines) =
            session.exec("cf create-service hana hdi-shared MyHANAApp-db");
        assert!(ok_hdi, "create hdi-shared failed: {hdi_lines:?}");

        // Update HANA Cloud with allowAllIPs, instanceMapping, and serviceStopped=true
        let (ok_upd, upd_lines) = session.exec(
            r#"cf update-service my-hana-db -c '{"data":{"allowAllIPs":true,"whitelistIPs":["0.0.0.0/0"],"serviceStopped":true},"instanceMapping":{"org":"sap-dev-org","space":"dev"}}'"#,
        );
        assert!(ok_upd, "update-service failed: {upd_lines:?}");
        assert!(upd_lines.iter().any(|l| l.text.contains("0.0.0.0/0")));
        assert!(upd_lines.iter().any(|l| l.text.contains("sap-dev-org")));
        assert!(upd_lines.iter().any(|l| l.text.contains("stopped")));

        {
            let inst = session
                .topology
                .active_space()
                .unwrap()
                .service_instances
                .iter()
                .find(|s| s.name == "my-hana-db")
                .expect("my-hana-db must exist");
            assert_eq!(inst.status, "stopped");
            assert_eq!(inst.mapped_org.as_deref(), Some("sap-dev-org"));
            assert_eq!(inst.mapped_space.as_deref(), Some("dev"));
            assert_eq!(inst.parameters["data"]["whitelistIPs"][0], "0.0.0.0/0");
        }

        // Start instance via -c <file.json> and verify deep merge retains whitelistIPs & mapping
        let (ok_start, start_lines) =
            session.exec("cf update-service my-hana-db -c hana-start.json");
        assert!(ok_start, "start via file failed: {start_lines:?}");
        assert!(start_lines.iter().any(|l| l.text.contains("running")));

        let (ok_info, info_lines) = session.exec("cf service my-hana-db");
        assert!(ok_info, "cf service failed: {info_lines:?}");
        let info_joined = info_lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(info_joined.contains("plan:"));
        assert!(info_joined.contains("hana"));
        assert!(info_joined.contains("running"));
        assert!(info_joined.contains("sap-dev-org / dev"));
        assert!(info_joined.contains("0.0.0.0/0"));

        // Verify VCAP_SERVICES includes rich hana-cloud and hana HDI credentials
        let vcap = session.topology.generate_vcap_services(None);
        let hc_arr = vcap["hana-cloud"].as_array().expect("hana-cloud VCAP array");
        assert_eq!(hc_arr.len(), 1);
        assert!(
            hc_arr[0]["credentials"]["sqlEndpoint"]
                .as_str()
                .is_some_and(|s| s.ends_with(":443"))
        );
        assert!(hc_arr[0]["credentials"]["database_id"].is_string());

        let hana_arr = vcap["hana"].as_array().expect("hana VCAP array");
        let my_hdi = hana_arr
            .iter()
            .find(|e| e["name"] == "MyHANAApp-db")
            .expect("MyHANAApp-db in VCAP_SERVICES");
        assert_eq!(my_hdi["plan"], "hdi-shared");
        assert_eq!(my_hdi["credentials"]["schema"], "SIM_MYHANAAPP_DB");

        // Missing instance returns clear error
        let (ok_missing, missing_lines) = session.exec("cf update-service does-not-exist -c '{}'");
        assert!(!ok_missing);
        assert!(missing_lines[0].text.contains("not found"));
    }

    #[test]
    fn btp_security_role_collections_create_add_role_assign_user_and_list() {
        let mut session = PlatformCliSession::new(&[], &RuntimeContext::default());

        let (ok_c, c_lines) = session.exec(
            r#"btp create security/role-collection MyHANAApp --description "MyHANAApp developer access""#,
        );
        assert!(ok_c, "create role-collection failed: {c_lines:?}");
        assert!(c_lines[0].text.contains("MyHANAApp"));

        let (ok_r, r_lines) =
            session.exec("btp add security/role Admin --to-role-collection MyHANAApp");
        assert!(ok_r, "add security/role failed: {r_lines:?}");

        let (ok_a, a_lines) = session.exec(
            "btp assign security/role-collection MyHANAApp --to-user dev@example.com --of-idp sap.default",
        );
        assert!(ok_a, "assign role-collection failed: {a_lines:?}");
        assert!(a_lines[0].text.contains("dev@example.com"));

        // Verify topology state
        let sub = session.topology.active_subaccount().unwrap();
        let rc = sub
            .role_collections
            .iter()
            .find(|r| r.name == "MyHANAApp")
            .expect("MyHANAApp role collection must exist in topology");
        assert_eq!(rc.description, "MyHANAApp developer access");
        assert!(rc.roles.contains(&"Admin".to_owned()));
        assert!(rc.users.contains(&"dev@example.com".to_owned()));

        // Verify table + JSON list output and branding rule
        let (ok_l, l_lines) = session.exec("btp list security/role-collection");
        assert!(ok_l);
        assert!(
            l_lines
                .iter()
                .any(|l| l.text.contains("MyHANAApp") && l.text.contains("dev@example.com"))
        );
        for l in &l_lines {
            assert!(!l.text.contains("BTP"), "forbidden BTP in: {}", l.text);
        }

        let (ok_lj, lj_lines) = session.exec(
            "btp --format json list security/role-collection | jq -r '.roleCollections[] | select(.name == \"MyHANAApp\") | .users[0]'",
        );
        assert!(ok_lj, "json list failed: {lj_lines:?}");
        assert_eq!(lj_lines[0].text, "dev@example.com");

        let (ok_u, u_lines) = session.exec("btp list security/user");
        assert!(ok_u);
        assert!(
            u_lines
                .iter()
                .any(|l| l.text.contains("dev@example.com") && l.text.contains("MyHANAApp"))
        );
    }

    #[test]
    fn developer_workflow_cds_npm_git_commands() {
        let srv_cds = WorkspaceFile {
            name: "srv/interaction_srv.cds".to_owned(),
            lang: Some("cds".to_owned()),
            content: r#"
using app.interactions from '../db/interactions';

service CatalogService @(path: '/odata/v4/catalog') @(requires: ['authenticated-user', 'Admin']) {
  @(restrict: [
    { grant: 'READ', to: ['Viewer', 'any'] },
    { grant: ['READ', 'WRITE'], to: 'Admin' }
  ])
  entity Interactions_Header as projection on interactions.Headers;
  entity Interactions_Items  as projection on interactions.Items;
}
"#
            .to_owned(),
        };
        let mut session = PlatformCliSession::new(&[srv_cds], &RuntimeContext::default());

        // cds --version
        let (ok_ver, ver_lines) = session.exec("cds --version");
        assert!(ok_ver);
        assert!(ver_lines.iter().any(|l| l.text.contains("@sap/cds: 10.")));
        assert!(ver_lines.iter().any(|l| l.text.contains("@sap/cds-dk: 10.")));
        assert!(ver_lines.iter().any(|l| l.text.contains("Node.js: 22.")));

        // cds init
        let (ok_init, init_lines) =
            session.exec("cds init MyHANAApp --add hana,xsuaa,mta,approuter");
        assert!(ok_init, "cds init failed: {init_lines:?}");
        assert!(init_lines.iter().any(|l| l.text.contains("db/")));
        assert!(init_lines.iter().any(|l| l.text.contains("srv/")));
        assert!(init_lines.iter().any(|l| l.text.contains("router/")));
        assert!(init_lines.iter().any(|l| l.text.contains("mta.yaml")));
        assert!(init_lines.iter().any(|l| l.text.contains("package.json")));
        assert!(session.files.iter().any(|f| f.name == "package.json"));

        // cds build --production
        let (ok_build, build_lines) = session.exec("cds build --production");
        assert!(ok_build, "cds build failed: {build_lines:?}");
        assert!(
            build_lines
                .iter()
                .any(|l| l.text.contains("gen/db/src/gen/") && l.text.contains(".hdbtable"))
        );
        assert!(
            build_lines
                .iter()
                .any(|l| l.text.contains("gen/db/src/gen/") && l.text.contains(".hdbview"))
        );

        // cds compile srv/ --to xsuaa > xs-security.json
        let (ok_comp, comp_lines) =
            session.exec("cds compile srv/ --to xsuaa > xs-security.json");
        assert!(ok_comp, "cds compile --to xsuaa failed: {comp_lines:?}");
        let xs_file = session
            .files
            .iter()
            .find(|f| f.name == "xs-security.json")
            .expect("xs-security.json written to VFS");
        let xs_json: serde_json::Value =
            serde_json::from_str(&xs_file.content).expect("valid xs-security.json");
        let scope_names: Vec<&str> = xs_json["scopes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["name"].as_str())
            .collect();
        assert!(scope_names.contains(&"$XSAPPNAME.Admin"));
        assert!(scope_names.contains(&"$XSAPPNAME.Viewer"));
        assert!(!scope_names.iter().any(|s| s.contains("authenticated-user")));
        assert!(!scope_names.iter().any(|s| s.contains(".any")));

        // cds bind -2 + --exec
        let (ok_b1, b1_lines) = session.exec("cds bind -2 MyHANAApp-dev:SharedDevKey");
        assert!(ok_b1, "cds bind failed: {b1_lines:?}");
        let (ok_b2, _) = session.exec("cds bind -2 MyHANAApp-auth:default");
        assert!(ok_b2);
        let cdsrc = session
            .files
            .iter()
            .find(|f| f.name == ".cdsrc-private.json")
            .expect(".cdsrc-private.json written to VFS");
        assert!(cdsrc.content.contains("MyHANAApp-dev"));
        assert!(cdsrc.content.contains("SharedDevKey"));
        assert!(cdsrc.content.contains("MyHANAApp-auth"));

        let (ok_exec, exec_lines) =
            session.exec("cds bind --exec -- npm start --prefix app/router");
        assert!(ok_exec, "cds bind --exec failed: {exec_lines:?}");
        assert!(exec_lines.iter().any(|l| l.text.contains("5000")));
        assert!(exec_lines.iter().any(|l| l.text.contains("VCAP_SERVICES")));

        // cds watch --profile hybrid
        let (ok_w, w_lines) = session.exec("cds watch --profile hybrid");
        assert!(ok_w);
        assert!(w_lines.iter().any(|l| l.text.contains("/odata/v4/catalog")));
        assert!(w_lines.iter().any(|l| l.text.contains("$metadata")));
        assert!(w_lines.iter().any(|l| l.text.contains("Interactions_Header")));
        assert!(w_lines.iter().any(|l| l.text.contains("hana-cloud")));

        // npm install (including Clean-Core --save diagnostic) & npm start
        let (ok_ng, ng_lines) = session.exec("npm install -g hana-cli");
        assert!(ok_ng);
        assert!(ng_lines.iter().any(|l| l.text.contains("hana-cli")));

        let (ok_ns, ns_lines) = session.exec("npm install @sap/cds-common-content --save");
        assert!(ok_ns);
        assert!(ns_lines.iter().any(|l| l.text.contains("npm 5")));
        assert!(
            session
                .diagnostics
                .iter()
                .any(|d| d.code == "NPM_DEPRECATED_SAVE" && d.quick_fix.is_some())
        );

        let (ok_start, start_lines) = session.exec("npm start");
        assert!(ok_start);
        assert!(start_lines.iter().any(|l| l.text.contains("4004")));

        // git init / add / commit / status / log
        let (ok_gi, _) = session.exec("git init");
        assert!(ok_gi);
        let (ok_ga, _) = session.exec("git add .");
        assert!(ok_ga);
        let (ok_gc, gc_lines) = session.exec(r#"git commit -m "Initial CAP HANA commit""#);
        assert!(ok_gc, "git commit failed: {gc_lines:?}");
        assert!(
            gc_lines
                .iter()
                .any(|l| l.text.contains("Initial CAP HANA commit"))
        );
        let (ok_gs, gs_lines) = session.exec("git status");
        assert!(ok_gs);
        assert!(
            gs_lines
                .iter()
                .any(|l| l.text.contains("nothing to commit, working tree clean"))
        );
        let (ok_gl, gl_lines) = session.exec("git log --oneline");
        assert!(ok_gl);
        assert!(
            gl_lines
                .iter()
                .any(|l| l.text.contains("Initial CAP HANA commit"))
        );

        // Branding check across new help outputs
        for help_cmd in ["cds --help", "npm --help", "git --help", "help"] {
            let (ok, lines) = session.exec(help_cmd);
            assert!(ok);
            for l in &lines {
                assert!(!l.text.contains("BTP"), "forbidden BTP in {help_cmd}: {}", l.text);
            }
        }
    }

    #[test]
    fn hana_cli_inspect_view_calcview_and_workspace_csv_query_simple() {
        let files = vec![
            WorkspaceFile {
                name: "db/src/V_INTERACTION.hdbcalculationview".to_owned(),
                lang: Some("xml".to_owned()),
                content: r#"<?xml version="1.0" encoding="UTF-8"?>
<Calculation:scenario id="V_INTERACTION">
  <logicalModel id="Join_1">
    <attributes>
      <attribute id="PARTNER" key="true"/>
      <attribute id="COUNTRY_CODE"/>
      <attribute id="TEXT"/>
      <attribute id="DATE"/>
      <attribute id="CURRENCY_CODE"/>
    </attributes>
    <baseMeasures>
      <measure id="PRICE"/>
    </baseMeasures>
  </logicalModel>
</Calculation:scenario>"#
                    .to_owned(),
            },
            WorkspaceFile {
                name: "db/data/app.interactions-Items.csv".to_owned(),
                lang: Some("csv".to_owned()),
                content: "ID;INTERACTION_ID;TEXT;PRICE;CURRENCY_CODE\n1;100;Very happy with SAP HANA Cloud;49.50;EUR\n2;100;Needs follow-up call;12.00;EUR\n3;101;Super HAPPY customer;99.00;USD\n"
                    .to_owned(),
            },
            WorkspaceFile {
                name: "db/src/get_interaction_stats.hdbprocedure".to_owned(),
                lang: Some("sql".to_owned()),
                content: "PROCEDURE \"GET_INTERACTION_STATS\" () LANGUAGE SQLSCRIPT AS BEGIN SELECT 1 FROM DUMMY; END;"
                    .to_owned(),
            },
        ];

        let mut session = PlatformCliSession::new(&files, &RuntimeContext::default());

        // 1. inspectView -v V_INTERACTION -o cds from workspace .hdbcalculationview
        let (ok_iv, iv_lines) = session.exec("hana-cli inspectView -v V_INTERACTION -o cds");
        assert!(ok_iv, "inspectView failed: {iv_lines:?}");
        let cds_out = iv_lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(cds_out.contains("@cds.persistence.exists"));
        assert!(cds_out.contains("@cds.persistence.calcview"));
        assert!(cds_out.contains("entity V_INTERACTION {"));
        assert!(cds_out.contains("key PARTNER"));
        assert!(cds_out.contains("String(10)"));
        assert!(cds_out.contains("COUNTRY_CODE"));
        assert!(cds_out.contains("String(3)"));
        assert!(cds_out.contains("TEXT"));
        assert!(cds_out.contains("String(1024)"));
        assert!(cds_out.contains("DATE"));
        assert!(cds_out.contains("Timestamp"));
        assert!(cds_out.contains("PRICE"));
        assert!(cds_out.contains("Decimal(10, 2)"));
        assert!(cds_out.contains("CURRENCY_CODE"));

        // 2. inspectView fallback when no .hdbcalculationview in VFS
        let mut empty_session = PlatformCliSession::new(&[], &RuntimeContext::default());
        let (ok_fb, fb_lines) = empty_session.exec("hana-cli inspectView -v V_INTERACTION -o cds");
        assert!(ok_fb, "inspectView fallback failed: {fb_lines:?}");
        assert!(fb_lines.iter().any(|l| l.text.contains("entity V_INTERACTION {")));

        // 3. tables, views, procedures see workspace artifacts
        let (ok_t, t_lines) = session.exec("hana-cli tables");
        assert!(ok_t);
        assert!(t_lines.iter().any(|l| l.text.contains("APP_INTERACTIONS_ITEMS")));

        let (ok_v, v_lines) = session.exec("hana-cli views");
        assert!(ok_v);
        assert!(v_lines.iter().any(|l| l.text.contains("V_INTERACTION")));

        let (ok_p, p_lines) = session.exec("hana-cli procedures");
        assert!(ok_p);
        assert!(p_lines.iter().any(|l| l.text.contains("GET_INTERACTION_STATS")));

        // 4. querySimple against workspace CSV table with LIKE '%happy%'
        let (ok_q, q_lines) = session.exec(
            r#"hana-cli querySimple 'SELECT "TEXT", "PRICE" FROM "APP_INTERACTIONS_ITEMS" WHERE "TEXT" LIKE '\''%happy%'\'' ORDER BY "PRICE" DESC' --format json"#,
        );
        assert!(ok_q, "querySimple LIKE failed: {q_lines:?}");
        let rows: serde_json::Value = serde_json::from_str(
            &q_lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .expect("JSON rows from querySimple");
        let arr = rows.as_array().expect("array");
        assert_eq!(arr.len(), 2, "should match both case-insensitive happy rows: {arr:?}");
        assert_eq!(arr[0]["TEXT"], "Super HAPPY customer");
        assert_eq!(arr[1]["TEXT"], "Very happy with SAP HANA Cloud");
    }

    #[test]
    fn approuter_logout_and_userapi_route_evaluation() {
        let topology = default_topology();
        let xs_app_json = r#"{
            "welcomeFile": "/index.html",
            "authenticationMethod": "route",
            "logout": {
                "logoutEndpoint": "/app-logout",
                "logoutPage": "/logout-complete.html"
            },
            "routes": [
                {
                    "source": "^/user-api(.*)",
                    "target": "$1",
                    "service": "sap-approuter-userapi"
                }
            ]
        }"#;
        let (doc, diags) =
            parse_and_validate_xs_app("xs-app.json", xs_app_json, &topology.destinations);
        assert!(diags.is_empty(), "expected clean xs-app.json: {diags:?}");
        let doc = doc.unwrap();

        let anon = mint_simulated_jwt(None, "anonymous", None, &[], &[]);
        let admin = mint_simulated_jwt(None, "admin", Some("admin@sap.example"), &[], &[]);

        // Logout endpoint returns 302 redirect to logoutPage
        let logout_res = evaluate_route(&doc, "GET", "/app-logout", Some(&admin), &topology.destinations);
        assert_eq!(logout_res.status, 302);
        assert_eq!(logout_res.rewritten_target.as_deref(), Some("/logout-complete.html"));
        assert_eq!(logout_res.target_type.as_deref(), Some("logout"));

        // sap-approuter-userapi defaults to xsuaa -> 401 for anonymous, 200 for authenticated
        let ua_anon = evaluate_route(&doc, "GET", "/user-api/attributes", Some(&anon), &topology.destinations);
        assert_eq!(ua_anon.status, 401);
        assert_eq!(ua_anon.service.as_deref(), Some("sap-approuter-userapi"));

        let ua_admin = evaluate_route(&doc, "GET", "/user-api/attributes", Some(&admin), &topology.destinations);
        assert_eq!(ua_admin.status, 200);
        assert_eq!(ua_admin.service.as_deref(), Some("sap-approuter-userapi"));
        assert_eq!(ua_admin.rewritten_target.as_deref(), Some("/attributes"));
    }
}
