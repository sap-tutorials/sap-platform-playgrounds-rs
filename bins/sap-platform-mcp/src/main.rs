//! `sap-platform-mcp` — Stateless pure-Rust **MCP server for SAP platform**.
//!
//! Exposes a Model Context Protocol (MCP) JSON-RPC 2.0 server over Streamable HTTP
//! (`POST /mcp`, `POST /mcp/platform`, `POST /mcp/cap`, `POST /mcp/python`, `GET /health`)
//! and newline-delimited stdio (`--stdio`) for the **SAP Business AI Platform** playgrounds
//! (SAP CAP, Python 3 + SAP HANA Cloud Vector Engine / SAP Generative AI Hub,
//! Cloud Foundry runtime on SAP platform & Kyma runtime on SAP platform simulator,
//! and the Virtual SAP Business AI Platform Mesh).

#![forbid(unsafe_code)]

mod protocol;
mod tools;

use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use clap::Parser;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Semaphore;

use crate::protocol::{
    JsonRpcRequest, JsonRpcResponse, SERVER_NAME, SERVER_VERSION, handle_rpc_request_sync,
    render_rpc_response,
};

/// Maximum accepted HTTP request body size (2 MiB) to protect 128M containers.
const MAX_MCP_BODY_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Parser)]
#[command(
    name = "sap-platform-mcp",
    version,
    about = "Stateless pure-Rust Model Context Protocol (MCP) server for SAP platform (CAP, Python, Simulator, and Virtual Mesh)"
)]
struct Cli {
    /// Run over line-delimited JSON-RPC 2.0 on stdin/stdout instead of HTTP.
    #[arg(long, env = "SAP_PLATFORM_MCP_STDIO")]
    stdio: bool,

    /// Run strictly stateless with zero filesystem or external service bindings.
    #[arg(long, env = "SAP_PLATFORM_MCP_STATELESS")]
    stateless: bool,

    /// HTTP bind host/IP address (default: 0.0.0.0).
    #[arg(
        long,
        alias = "host",
        env = "SAP_PLATFORM_MCP_BIND",
        default_value = "0.0.0.0"
    )]
    bind: String,

    /// HTTP listen port (default: $PORT if set, otherwise 2237).
    #[arg(long, env = "PORT", default_value_t = 2237)]
    port: u16,

    /// Maximum concurrent CPU-bound sandbox evaluations.
    #[arg(long, env = "SAP_PLATFORM_MCP_MAX_CONCURRENT", default_value_t = 8)]
    max_concurrent: usize,
}

#[derive(Clone)]
struct AppState {
    mode_label: &'static str,
    semaphore: Arc<Semaphore>,
}

impl AppState {
    fn new(stateless: bool, max_concurrent: usize) -> Self {
        Self {
            mode_label: if stateless {
                "stateless-cloud"
            } else {
                "stateless-local"
            },
            semaphore: Arc::new(Semaphore::new(max_concurrent.max(1))),
        }
    }
}

fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/health/ready", get(health_handler))
        .route("/mcp", post(mcp_http_handler))
        .route("/mcp/platform", post(mcp_http_handler))
        .route("/mcp/cap", post(mcp_http_handler))
        .route("/mcp/python", post(mcp_http_handler))
        .layer(DefaultBodyLimit::max(MAX_MCP_BODY_BYTES))
        .with_state(state)
}

async fn health_handler(State(state): State<AppState>) -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "service": SERVER_NAME,
            "version": SERVER_VERSION,
            "mode": state.mode_label,
            "runtimes": ["cap", "python", "platform", "mesh"],
        })),
    )
        .into_response()
}

async fn mcp_http_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let req: JsonRpcRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(err) => {
            let resp =
                JsonRpcResponse::err(Value::Null, -32700, format!("Parse error: {err}"), None);
            return render_rpc_response(StatusCode::BAD_REQUEST, &headers, &resp);
        }
    };

    if req.method.starts_with("notifications/") && req.id.is_none() {
        return StatusCode::ACCEPTED.into_response();
    }

    let rpc_resp = dispatch_rpc_async(&state, req).await;
    render_rpc_response(StatusCode::OK, &headers, &rpc_resp)
}

async fn dispatch_rpc_async(state: &AppState, req: JsonRpcRequest) -> JsonRpcResponse {
    let _permit = match Arc::clone(&state.semaphore).acquire_owned().await {
        Ok(p) => p,
        Err(_) => {
            return JsonRpcResponse::err(
                req.id.unwrap_or(Value::Null),
                -32000,
                "Server concurrency limiter closed",
                None,
            );
        }
    };
    let mode_label = state.mode_label;
    match tokio::task::spawn_blocking(move || handle_rpc_request_sync(mode_label, req)).await {
        Ok(resp) => resp,
        Err(err) => JsonRpcResponse::err(
            Value::Null,
            -32603,
            format!("Internal sandbox worker error: {err}"),
            None,
        ),
    }
}

async fn run_stdio_loop(state: AppState) -> Result<(), std::io::Error> {
    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    let mut stdout = tokio::io::stdout();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(err) => {
                let resp =
                    JsonRpcResponse::err(Value::Null, -32700, format!("Parse error: {err}"), None);
                let out = serde_json::to_string(&resp).unwrap_or_default();
                stdout.write_all(out.as_bytes()).await?;
                stdout.write_all(b"\n").await?;
                stdout.flush().await?;
                continue;
            }
        };
        if req.method.starts_with("notifications/") && req.id.is_none() {
            continue;
        }
        let resp = dispatch_rpc_async(&state, req).await;
        let out = serde_json::to_string(&resp).unwrap_or_default();
        stdout.write_all(out.as_bytes()).await?;
        stdout.write_all(b"\n").await?;
        stdout.flush().await?;
    }
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let state = AppState::new(cli.stateless, cli.max_concurrent);

    if cli.stdio {
        if let Err(err) = run_stdio_loop(state).await {
            eprintln!("error: stdio MCP loop terminated: {err}");
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }

    let addr: SocketAddr = match format!("{}:{}", cli.bind, cli.port).parse() {
        Ok(a) => a,
        Err(err) => {
            eprintln!(
                "error: invalid bind address '{}:{}': {err}",
                cli.bind, cli.port
            );
            return ExitCode::FAILURE;
        }
    };

    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(err) => {
            eprintln!("error: failed to bind {addr}: {err}");
            return ExitCode::FAILURE;
        }
    };

    eprintln!(
        "{SERVER_NAME} v{SERVER_VERSION} (MCP server for SAP platform) listening on http://{addr}"
    );
    eprintln!("  mode:      {}", state.mode_label);
    eprintln!("  endpoints: POST /mcp, /mcp/platform, /mcp/cap, /mcp/python");
    eprintln!("  health:    GET  http://{addr}/health");

    let app = build_router(state);
    if let Err(err) = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
    {
        eprintln!("error: HTTP server failed: {err}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    fn test_state() -> AppState {
        AppState::new(true, 4)
    }

    async fn post_json(app: &Router, path: &str, payload: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri(path)
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .expect("valid request");
        let resp = app.clone().oneshot(req).await.expect("oneshot response");
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .expect("body bytes");
        if bytes.is_empty() {
            return (status, Value::Null);
        }
        let parsed: Value = serde_json::from_slice(&bytes).expect("valid JSON response");
        (status, parsed)
    }

    #[tokio::test]
    async fn health_endpoint_and_all_mcp_routes_work() {
        let app = build_router(test_state());

        let health_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(health_resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(health_resp.into_body(), 65_536)
            .await
            .unwrap();
        let health: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(health["status"], "ok");
        assert_eq!(health["service"], "sap-platform-mcp");
        assert_eq!(
            health["runtimes"],
            json!(["cap", "python", "platform", "mesh"])
        );

        for path in ["/mcp", "/mcp/platform", "/mcp/cap", "/mcp/python"] {
            let (status, init) = post_json(
                &app,
                path,
                json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "initialize",
                    "params": { "protocolVersion": "2025-03-26" }
                }),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "failed initialize on {path}");
            assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
            assert_eq!(init["result"]["serverInfo"]["name"], "sap-platform-mcp");
            assert!(
                !init.to_string().contains("BTP"),
                "initialize response must never contain 'BTP'"
            );

            // Notification without id -> 202 Accepted
            let (notif_status, _) = post_json(
                &app,
                path,
                json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/initialized"
                }),
            )
            .await;
            assert_eq!(notif_status, StatusCode::ACCEPTED);

            // Ping
            let (ping_status, ping) = post_json(
                &app,
                path,
                json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }),
            )
            .await;
            assert_eq!(ping_status, StatusCode::OK);
            assert_eq!(ping["result"], json!({}));
        }
    }

    #[tokio::test]
    async fn tools_list_exposes_all_sixteen_tools_with_valid_schemas_and_branding() {
        let app = build_router(test_state());
        let (status, resp) = post_json(
            &app,
            "/mcp",
            json!({ "jsonrpc": "2.0", "id": 10, "method": "tools/list" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let tools = resp["result"]["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 16);

        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        for expected in [
            "cap_compile_cds",
            "cap_odata_request",
            "cap_check_workspace",
            "cap_run_tests",
            "cap_import_external",
            "python_run_workspace",
            "python_check_workspace",
            "python_run_notebook",
            "platform_sim_run_cli",
            "platform_sim_eval_route",
            "platform_sim_lint_mta",
            "platform_mesh_request",
            "platform_list_starters",
            "platform_cli_session",
            "platform_mcp_gateway",
            "platform_event_mesh_pipeline",
        ] {
            assert!(names.contains(&expected), "missing tool {expected}");
        }

        let serialized = resp.to_string();
        assert!(
            !serialized.contains("BTP"),
            "tools/list must use SAP Business AI Platform naming, never BTP"
        );
    }

    #[test]
    fn cap_tools_compile_check_and_execute_odata() {
        let files = json!([
            {
                "name": "db/schema.cds",
                "content": "namespace my.shop;\nentity Books { key ID: Integer; title: String(100) @assert.notNull; stock: Integer; }\n"
            },
            {
                "name": "srv/cat-service.cds",
                "content": "using { my.shop as my } from '../db/schema';\nservice CatalogService @(path: '/odata/v4/catalog', requires: 'authenticated-user') {\n  entity Books as projection on my.Books;\n}\n"
            },
            {
                "name": "db/data/my.shop-Books.csv",
                "content": "ID;title;stock\n1;Clean Core CAP;25\n2;Rust WASM Guide;10\n"
            }
        ]);

        let compiled = tools::dispatch_tool("cap_compile_cds", &json!({ "files": files }));
        assert_eq!(compiled["isError"], false);
        assert_eq!(compiled["structuredContent"]["ok"], true);
        assert!(
            compiled["structuredContent"]["hanaDdl"]
                .as_str()
                .unwrap()
                .contains("CREATE COLUMN TABLE")
        );

        let checked = tools::dispatch_tool("cap_check_workspace", &json!({ "files": files }));
        assert_eq!(checked["isError"], false);
        assert_eq!(checked["structuredContent"]["ok"], true);
        assert_eq!(checked["structuredContent"]["errorCount"], 0);

        // Anonymous request -> 401
        let unauth = tools::dispatch_tool(
            "cap_odata_request",
            &json!({
                "files": files,
                "method": "GET",
                "path": "/odata/v4/catalog/Books"
            }),
        );
        assert_eq!(unauth["structuredContent"]["response"]["status"], 401);

        // Authenticated request -> 200
        let auth = tools::dispatch_tool(
            "cap_odata_request",
            &json!({
                "files": files,
                "method": "GET",
                "path": "/odata/v4/catalog/Books?$orderby=ID asc",
                "user": "alice@sap.example",
                "roles": ["viewer"]
            }),
        );
        assert_eq!(auth["isError"], false);
        assert_eq!(auth["structuredContent"]["response"]["status"], 200);
        assert_eq!(
            auth["structuredContent"]["response"]["json"]["value"][0]["title"],
            "Clean Core CAP"
        );
    }

    #[test]
    fn python_tools_run_and_check_workspace() {
        let py_res = tools::dispatch_tool(
            "python_run_workspace",
            &json!({
                "code": "from hdbcli import dbapi\nconn = dbapi.connect()\ncur = conn.cursor()\ncur.execute('SELECT COUNT(*) FROM /DMO/FLIGHT')\nprint('FLIGHTS:', cur.fetchone()[0])\n"
            }),
        );
        assert_eq!(py_res["isError"], false);
        assert_eq!(py_res["structuredContent"]["ok"], true);
        assert!(
            py_res["structuredContent"]["console"][0]["text"]
                .as_str()
                .unwrap()
                .contains("FLIGHTS:")
        );

        let bad_py = tools::dispatch_tool(
            "python_check_workspace",
            &json!({ "code": "def broken(:\n    pass\n", "fileName": "bad.py" }),
        );
        assert_eq!(bad_py["isError"], false);
        assert_eq!(bad_py["structuredContent"]["ok"], false);
        assert_eq!(bad_py["structuredContent"]["diagnosticCount"], 1);
    }

    #[test]
    fn platform_sim_tools_cli_route_and_mta_lint() {
        let cli_res = tools::dispatch_tool(
            "platform_sim_run_cli",
            &json!({
                "commands": [
                    "cf create-service postgresql-db development orders-pg",
                    "cf push orders-api -m 256M",
                    "cf bind-service orders-api orders-pg"
                ]
            }),
        );
        assert_eq!(cli_res["isError"], false);
        assert_eq!(cli_res["structuredContent"]["ok"], true);
        assert!(
            cli_res["structuredContent"]["vcapServices"]["postgresql-db"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        );

        let route_files = json!([
            {
                "name": "xs-security.json",
                "content": "{\"xsappname\":\"demo-app\",\"tenant-mode\":\"dedicated\",\"scopes\":[{\"name\":\"$XSAPPNAME.Viewer\"}],\"role-templates\":[{\"name\":\"Viewer\",\"scope-references\":[\"$XSAPPNAME.Viewer\"]}]}"
            },
            {
                "name": "xs-app.json",
                "content": "{\"authenticationMethod\":\"route\",\"routes\":[{\"source\":\"^/api/(.*)$\",\"target\":\"/odata/v4/catalog/$1\",\"destination\":\"cap-bookshop\",\"authenticationType\":\"xsuaa\",\"scope\":\"$XSAPPNAME.Viewer\"}]}"
            }
        ]);
        let route_200 = tools::dispatch_tool(
            "platform_sim_eval_route",
            &json!({
                "files": route_files,
                "method": "GET",
                "path": "/api/Books",
                "persona": "viewer"
            }),
        );
        assert_eq!(route_200["structuredContent"]["routeEval"]["status"], 200);

        let route_401 = tools::dispatch_tool(
            "platform_sim_eval_route",
            &json!({
                "files": route_files,
                "method": "GET",
                "path": "/api/Books",
                "persona": "anonymous"
            }),
        );
        assert_eq!(route_401["structuredContent"]["routeEval"]["status"], 401);

        let bad_mta = "_schema-version: \"3.3.0\"\nID: bad-mta\nversion: 1.0.0\nmodules:\n  - name: a\n    type: nodejs\n    provides: [{ name: api-a }]\n    requires: [{ name: api-b }, { name: ghost-db }]\n  - name: b\n    type: nodejs\n    provides: [{ name: api-b }]\n    requires: [{ name: api-a }]\n";
        let mta_res = tools::dispatch_tool("platform_sim_lint_mta", &json!({ "mtaYaml": bad_mta }));
        assert_eq!(mta_res["isError"], false);
        assert_eq!(mta_res["structuredContent"]["ok"], false);
        assert_eq!(mta_res["structuredContent"]["graph"]["hasCycle"], true);
    }

    #[test]
    fn platform_mesh_and_list_starters_tools_work() {
        let starters = tools::dispatch_tool("platform_list_starters", &json!({}));
        assert_eq!(starters["isError"], false);
        assert_eq!(starters["structuredContent"]["ok"], true);
        assert!(starters["structuredContent"]["count"].as_u64().unwrap_or(0) >= 1);

        let mesh_files = json!([
            {
                "name": "xs-security.json",
                "content": "{\"xsappname\":\"bookshop-mesh\",\"tenant-mode\":\"dedicated\",\"scopes\":[{\"name\":\"$XSAPPNAME.Viewer\"}],\"role-templates\":[{\"name\":\"Viewer\",\"scope-references\":[\"$XSAPPNAME.Viewer\"]}]}"
            },
            {
                "name": "xs-app.json",
                "content": "{\"authenticationMethod\":\"route\",\"routes\":[{\"source\":\"^/api/(.*)$\",\"target\":\"/odata/v4/catalog/$1\",\"destination\":\"cap-bookshop\",\"authenticationType\":\"xsuaa\",\"scope\":\"$XSAPPNAME.Viewer\"}]}"
            },
            {
                "name": "db/schema.cds",
                "content": "namespace my.bookshop;\nentity Books { key ID: Integer; title: String(100); stock: Integer; }\n"
            },
            {
                "name": "srv/cat-service.cds",
                "content": "using { my.bookshop as my } from '../db/schema';\nservice CatalogService @(path: '/odata/v4/catalog') { entity Books as projection on my.Books; }\n"
            }
        ]);

        let mesh_res = tools::dispatch_tool(
            "platform_mesh_request",
            &json!({
                "files": mesh_files,
                "method": "GET",
                "path": "/api/Books",
                "persona": "viewer"
            }),
        );
        assert_eq!(mesh_res["isError"], false);
        assert_eq!(mesh_res["structuredContent"]["response"]["status"], 200);
        assert!(
            mesh_res["structuredContent"]["trace"]["hops"]
                .as_array()
                .is_some_and(|h| !h.is_empty())
        );
    }

    #[test]
    fn v02_six_new_mcp_tools_execute_end_to_end() {
        // 1. cap_run_tests
        let cap_files = json!([
            {
                "name": "db/schema.cds",
                "content": "namespace my.shop;\nentity Books { key ID: Integer; title: String(100); stock: Integer; }\n"
            },
            {
                "name": "srv/cat-service.cds",
                "content": "using { my.shop as my } from '../db/schema';\nservice CatalogService @(path: '/odata/v4/catalog') { entity Books as projection on my.Books; }\n"
            },
            {
                "name": "db/data/my.shop-Books.csv",
                "content": "ID;title;stock\n1;Clean Core CAP;25\n"
            },
            {
                "name": "test/catalog.test.js",
                "content": "const cds = require('@sap/cds');\ndescribe('Catalog', () => {\n  const { GET, expect } = cds.test();\n  it('lists books', async () => {\n    const r = await GET('/odata/v4/catalog/Books');\n    expect(r.status).to.equal(200);\n    expect(r.data.value).to.have.lengthOf(1);\n  });\n});\n"
            }
        ]);
        let test_res = tools::dispatch_tool("cap_run_tests", &json!({ "files": cap_files }));
        assert_eq!(test_res["isError"], false);
        assert_eq!(test_res["structuredContent"]["ok"], true);
        assert_eq!(test_res["structuredContent"]["passed"], 1);

        // 2. cap_import_external
        let imp_res = tools::dispatch_tool(
            "cap_import_external",
            &json!({
                "fileName": "orders.json",
                "content": "{\"openapi\":\"3.0.3\",\"info\":{\"title\":\"Orders API\"},\"components\":{\"schemas\":{\"Order\":{\"type\":\"object\",\"properties\":{\"id\":{\"type\":\"integer\"},\"amount\":{\"type\":\"number\"}}}}}}"
            }),
        );
        assert_eq!(imp_res["isError"], false);
        assert_eq!(imp_res["structuredContent"]["ok"], true);
        assert_eq!(imp_res["structuredContent"]["entities"], json!(["Order"]));

        // 3. python_run_notebook
        let nb_res = tools::dispatch_tool(
            "python_run_notebook",
            &json!({
                "cells": [
                    { "id": "c1", "kind": "code", "source": "x = 21\nprint('set', x)" },
                    { "id": "c2", "kind": "code", "source": "x * 2" }
                ]
            }),
        );
        assert_eq!(nb_res["isError"], false);
        assert_eq!(nb_res["structuredContent"]["ok"], true);
        assert_eq!(nb_res["structuredContent"]["cells"][1]["resultText"], "42");

        // 4. platform_cli_session
        let cli_res = tools::dispatch_tool(
            "platform_cli_session",
            &json!({
                "command": "btp --format json list accounts/subaccount | jq '.subaccounts | length'",
                "completePrefix": "hana-cli inspectTable /DMO/F"
            }),
        );
        assert_eq!(cli_res["isError"], false);
        assert_eq!(cli_res["structuredContent"]["ok"], true);
        assert!(
            cli_res["structuredContent"]["completions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c == "hana-cli inspectTable /DMO/FLIGHT")
        );

        // 5. platform_mcp_gateway
        let gw_res = tools::dispatch_tool(
            "platform_mcp_gateway",
            &json!({
                "files": cap_files,
                "method": "tools/call",
                "toolName": "list_Books",
                "arguments": { "top": 1 },
                "persona": "developer"
            }),
        );
        assert_eq!(gw_res["isError"], false);
        assert_eq!(gw_res["structuredContent"]["ok"], true);
        assert_eq!(
            gw_res["structuredContent"]["result"]["structuredContent"]["value"][0]["title"],
            "Clean Core CAP"
        );

        // 6. platform_event_mesh_pipeline
        let ev_res = tools::dispatch_tool(
            "platform_event_mesh_pipeline",
            &json!({
                "files": [{
                    "name": "subscriber.py",
                    "content": "import json, os\nfrom hdbcli import dbapi\nfrom gen_ai_hub.proxy.native.openai import embeddings\ne = json.loads(os.getenv('EVENT_JSON', '{}'))\nd = e['data']\nv = embeddings.create(input=d['title'] + ' ' + d['content']).data[0].embedding\nwith dbapi.connect() as c:\n    cur = c.cursor()\n    cur.execute('INSERT INTO SAP_DOCS_VECTORS (ID, TITLE, CONTENT, EMBEDDING) VALUES (?, ?, ?, ?)', (105, d['title'], d['content'], json.dumps(v)))\nprint('INGESTED', d['title'])\n"
                }],
                "event": {
                    "topic": "sap/s4/order/created",
                    "data": {
                        "title": "Fiori UI5 Horizon Table Bulletin",
                        "content": "Fiori UI5 Horizon frontend annotation table UX bulletin for live orders."
                    }
                },
                "queryAfter": "Fiori UI5 Horizon frontend annotation table UX"
            }),
        );
        assert_eq!(ev_res["isError"], false);
        assert_eq!(ev_res["structuredContent"]["ok"], true);
        assert_eq!(
            ev_res["structuredContent"]["ragResult"]["topDocuments"][0]["title"],
            "Fiori UI5 Horizon Table Bulletin"
        );
    }
}
