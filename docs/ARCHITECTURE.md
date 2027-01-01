# Architecture — `sap-platform-playgrounds-rs`

`sap-platform-playgrounds-rs` is a pure-Rust, zero-OS, WebAssembly-first workspace providing deterministic educational sandboxes for **SAP Business AI Platform** and a stateless **Model Context Protocol (MCP)** server (**MCP server for SAP platform**) for `developers.sap.com` tutorials and AI coding agents.

---

## 1. Workspace Topology

```text
sap-platform-playgrounds-rs/
├── crates/
│   ├── sap-playground-core   Shared types, fuel/memory ceilings, Virtual HTTP Mesh traits, seed datasets
│   ├── sap-platform-sim      SAP Business AI Platform simulator (btp/cf/mbt CLIs, XSUAA, AppRouter, MTA)
│   ├── sap-cap-playground    Pure-Rust CAP CDS compiler, CQL in-memory DB, OData V4 router & JS handler VM
│   ├── sap-python-playground Pure-Rust Python 3 VM + SAP HANA Cloud Vector Engine & Generative AI Hub shims
│   ├── sap-platform-mesh     Virtual SAP Business AI Platform Mesh composing all runtimes over in-memory HTTP
│   └── sap-platform-wasm     Single JSON-over-WASM facade (wasm-bindgen) + curated starter catalog
├── bins/
│   └── sap-platform-mcp      Stateless Model Context Protocol (MCP) server for SAP platform (HTTP + stdio)
├── mta/
│   └── sap-platform-mcp/     Zero-binding Cloud Foundry runtime on SAP platform MTA descriptor (128M musl)
└── docs/
    └── ARCHITECTURE.md       This document
```

All core crates enforce `#![forbid(unsafe_code)]`, carry zero C/OpenSSL/SQLite native dependencies, and compile cleanly to both `wasm32-unknown-unknown` and static `x86_64-unknown-linux-musl`.

---

## 2. The Four Pure-Rust Runtimes

1. **SAP Business AI Platform Simulator (`sap-platform-sim`)**
   - In-memory account hierarchy covering Global Account → Directories → Subaccounts → Entitlements → **Cloud Foundry runtime on SAP platform** (Orgs, Spaces, Apps, Service Instances, Bindings, Routes) and **Kyma runtime on SAP platform** (Namespaces, Deployments, Service Bindings).
   - Interactive `btp`, `cf`, and `mbt` CLI interpreter with deprecated `cf` v8 flag diagnostics + Quick Fixes and live `VCAP_SERVICES` / `VCAP_APPLICATION` generation.
   - **OAuth 2.0 service on SAP platform / XSUAA (`xs-security.json`)** validator and deterministic persona JWT minter (`HS256-SIM`), **Application Router (`xs-app.json`)** regex/capture/scope route debugger (`200`/`401`/`403`/`404`), **Destination Service & Cloud Connector** resolver, and **`mta.yaml`** topological linter & simulated deploy.

2. **Node.js CAP Playground (`sap-cap-playground`)**
   - Pure-Rust CDS lexer, parser, and compiler emitting CSN JSON, SQLite DDL, SAP HANA Cloud column-table DDL, and OData V4 EDMX `$metadata`.
   - In-memory CSV- and Bookshop-seeded CQL database (`CapDatabase`) serving full OData V4 (`$metadata`, CRUD, `$filter`, `$orderby`, `$select`, `$top`, `$skip`, `$count`, `$expand`, `$search`, bound/unbound actions & functions, JSON `$batch`) with `@requires` and `@restrict` RBAC enforcement.
   - Deterministic, fuel-capped pure-Rust JavaScript handler VM (`cds.service.impl`, `cds.ApplicationService`, `before`/`on`/`after`, CQL `SELECT`/`INSERT`/`UPDATE`/`DELETE`, `cds.connect.to`, `req.user`, `req.error`/`req.reject`) plus CAP 10 clean-core diagnostics with Quick Fixes.

3. **Python 3 + SAP Mock Shims Playground (`sap-python-playground`)**
   - Deterministic, fuel-capped pure-Rust Python 3 lexer, AST parser, and VM supporting multi-file imports, classes, comprehensions, context managers, exceptions, and core stdlib (`json`, `re`, `math`, `statistics`, `csv`, `datetime`, `collections`, `os`).
   - Built-in SAP educational mock shims:
     - `hdbcli.dbapi` with in-memory SAP HANA SQL (`GROUP BY`, aggregates, DML/DDL) and **SAP HANA Cloud Vector Engine** (`TO_REAL_VECTOR`, `COSINE_SIMILARITY`, `L2DISTANCE`) over pre-seeded `SAP_DOCS_VECTORS` and `/DMO/*` datasets.
     - `hana_ml.dataframe` (`ConnectionContext`, lazy `DataFrame` `.filter/.select/.sort/.collect`).
     - `gen_ai_hub` (native OpenAI and LangChain proxies) and `ai_core_sdk` (`AICoreV2Client`) deterministic SAP Generative AI Hub shims.
     - `cfenv` and `sap.cf_logging` wired to live `VCAP_SERVICES`, plus `requests` routed into the Virtual Platform Mesh.

4. **ABAP Cloud OData V4 Integration (via Virtual Platform Mesh)**
   - Exposes pre-seeded `/DMO/*` Flight Reference OData V4 endpoints inside the Virtual Platform Mesh so CAP `cds.connect.to('abap-flight-rap')`, Python `requests`, and Application Router destinations can call ABAP Cloud services end-to-end without leaving the browser sandbox.

---

## 3. Virtual SAP Business AI Platform Mesh (`sap-platform-mesh`)

`sap-platform-mesh` links all four runtimes through `sap_playground_core::VirtualMeshHandler` and records every hop in `MeshTrace`:

```text
Inbound VirtualHttpRequest
   │
   ▼
[1] Application Router (xs-app.json)
   │  regex match + target rewrite + auth type check
   ▼
[2] OAuth 2.0 service on SAP platform / XSUAA (xs-security.json)
   │  persona JWT minting + $XSAPPNAME scope verification (401 / 403 / 200)
   ▼
[3] Destination Service & Cloud Connector (destinations.json / topology)
   │  proxy type resolution (Internet / OnPremise virtual host mapping)
   ▼
[4] Downstream Runtime Dispatch (in-memory Virtual HTTP Bus)
   ├── CAP OData V4 + JS Handlers (can fan out via cds.connect.to)
   ├── Python 3 AI / HANA Worker  (can fan out via requests)
   └── ABAP Cloud /DMO/* OData V4 Service
```

Every execution is stateless and returns the final `VirtualHttpResponse`, ordered `MeshHop` trace, console logs, diagnostics, live `VCAP_SERVICES`, minted JWT claims, and total instruction fuel consumed.

---

## 4. Security & Deterministic Sandbox Ceilings

Compile-time limits in `crates/sap-playground-core/src/limits.rs` guard both browser WASM tabs and multi-tenant MCP HTTP instances against infinite loops and memory exhaustion:

| Ceiling | Constant | Value |
|---|---|---|
| Default VM instruction fuel | `DEFAULT_FUEL` | `250,000` |
| Hard maximum VM instruction fuel | `HARD_MAX_FUEL` | `1,000,000` |
| Maximum VM heap allocations | `HARD_MAX_HEAP_OBJECTS` | `100,000` |
| Maximum workspace files | `MAX_WORKSPACE_FILES` | `32` |
| Maximum workspace total bytes | `MAX_WORKSPACE_SOURCE_BYTES` | `512 KiB` |
| Maximum rows per in-memory DB table | `MAX_DB_TABLE_ROWS` | `5,000` |
| Maximum console entries / bytes | `MAX_CONSOLE_ENTRIES` / `MAX_CONSOLE_BYTES` | `1,000` / `256 KiB` |
| Maximum HTTP MCP request body | `MAX_MCP_BODY_BYTES` | `2 MiB` |

Additional hardening guarantees:
- `#![forbid(unsafe_code)]` across all core crates and `sap-platform-mcp`.
- Zero filesystem, socket, subprocess, or environment secret access from user code.
- Simulated credentials in `VCAP_SERVICES` and JWTs use explicit `simulated-sandbox-*` prefixes and `HS256-SIM` headers so they can never be confused with production tokens.

---

## 5. Browser WebAssembly & Strict CSP Design (`sap-platform-wasm`)

`sap-platform-wasm` exposes a compact `wasm-bindgen` JSON-in / JSON-out facade compiled for `wasm32-unknown-unknown` (`opt-level = "z"`, `lto = "fat"`, `panic = "abort"`):
- **Strict Content Security Policy (CSP) compatible:** requires only `script-src 'self' 'wasm-unsafe-eval'` — never `'unsafe-eval'` or JavaScript `new Function` / `eval`.
- **Zero COOP/COEP overhead:** single-threaded synchronous/worker WASM execution with no `SharedArrayBuffer` requirement, allowing seamless embedding inside `developers.sap.com` tutorial pages alongside third-party media embeds.
- **Isolated FFI boundary:** `wasm-bindgen` bindings are confined strictly to `crates/sap-platform-wasm`, keeping all execution engines 100% testable natively via `cargo test`.

---

## 6. `tutorials-ims` & Model Context Protocol (MCP) Integration

`bins/sap-platform-mcp` packages all runtimes into a single static musl binary (`128M` RAM, `binary_buildpack`, `cflinuxfs5`, zero service bindings) deployed via `mta/sap-platform-mcp/mta.yaml` on the **Cloud Foundry runtime on SAP platform**:

- **Transports:**
  - Streamable HTTP JSON-RPC 2.0 (`protocolVersion: "2025-03-26"`, supporting both `application/json` and SSE `text/event-stream`):
    - `POST /mcp`
    - `POST /mcp/platform`
    - `POST /mcp/cap`
    - `POST /mcp/python`
    - `GET /health` (and `/health/ready`) returning `{ "status": "ok", "service": "sap-platform-mcp", "runtimes": ["cap", "python", "platform", "mesh"] }`
  - Local IDE newline-delimited JSON-RPC 2.0 via `--stdio`.
- **AppRouter integration in `tutorials-ims`:**
  - `tutorials-ims` routes `https://developers.sap.com/mcp/platform`, `/mcp/cap`, and `/mcp/python` directly to the `srv-mcp-platform-api` destination provided by `sap-platform-mcp`.
  - Concurrency is bounded via an internal Tokio semaphore (`SAP_PLATFORM_MCP_MAX_CONCURRENT=8`) running each sandbox invocation on a blocking worker thread to keep HTTP health probes responsive.
- **Exposed MCP Tools (10):**
  - CAP: `cap_compile_cds`, `cap_odata_request`, `cap_check_workspace`
  - Python: `python_run_workspace`, `python_check_workspace`
  - SAP Business AI Platform Simulator: `platform_sim_run_cli`, `platform_sim_eval_route`, `platform_sim_lint_mta`
  - Virtual Platform Mesh & Starters: `platform_mesh_request`, `platform_list_starters`
