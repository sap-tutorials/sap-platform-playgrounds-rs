# sap-platform-playgrounds-rs

Educational pure-Rust **SAP Business AI Platform** multi-runtime WebAssembly playground workspace powering interactive tutorials and the Fiori Horizon Web IDE on [`developers.sap.com`](https://developers.sap.com).

> **Educational Sandbox — Not a Production Runtime**
> `sap-platform-playgrounds-rs` is a stateless, deterministic, fuel-capped in-memory learning sandbox pre-seeded with public `/DMO/*` Flight Reference, Bookshop, and sample SAP HANA Cloud Vector datasets. It is licensed under the **[SAP Developer License Agreement (Version 3.2)](LICENSE)** for non-production learning, tutorial execution, and development targeting **SAP Business AI Platform**, **SAP Cloud Application Programming Model (CAP)**, **SAP HANA Cloud**, and **SAP AI Core**.

## Included Pure-Rust Runtimes

1. **`sap-platform-sim` — SAP Business AI Platform Simulator**
   - Interactive `btp` CLI and `cf` CLI interpreter mutating a live in-memory account topology (Global Account → Directories → Subaccounts → Entitlements → **Cloud Foundry runtime on SAP platform** Orgs/Spaces & **Kyma runtime on SAP platform** Namespaces).
   - Live `VCAP_SERVICES` / `VCAP_APPLICATION` generator, **AppRouter (`xs-app.json`)** route debugger, **OAuth 2.0 service on SAP platform / XSUAA (`xs-security.json`)** validator & persona JWT minter, **Destination Service & Cloud Connector** resolver, **`mta.yaml`** linter / dependency graph / simulated `mbt build` & `cf deploy`, plus Event Mesh, Credential Store, and Audit Log simulators.
2. **`sap-cap-playground` — Node.js CAP Playground**
   - Pure-Rust CDS lexer, parser, and CSN compiler emitting CSN JSON, SQLite & SAP HANA Cloud DDL, and OData V4 EDMX `$metadata`.
   - In-memory CSV-seeded relational & CQL engine with full OData V4 (`$metadata`, CRUD, `$filter`, `$orderby`, `$select`, `$top`, `$skip`, `$count`, `$expand`, `$search`, bound/unbound actions & functions, `$batch`) and `@requires`/`@restrict` authorization enforcement.
   - Fuel-capped pure-Rust CAP JavaScript handler VM (`cds.service.impl`, `ApplicationService`, `this.before/on/after`, `SELECT`/`INSERT`/`UPDATE`/`DELETE`, `cds.connect.to`, `req.user`, `req.error`/`req.reject`) with zero browser `eval` and CAP 10 clean-core diagnostics.
3. **`sap-python-playground` — Python 3 + SAP Mock Shims Playground**
   - Pure-Rust fuel-capped Python 3 interpreter with SAP mock shims:
     - `hdbcli.dbapi` with in-memory SAP HANA SQL and **SAP HANA Cloud Vector Engine** (`TO_REAL_VECTOR`, `COSINE_SIMILARITY`, `L2DISTANCE`).
     - `hana_ml.dataframe` (`ConnectionContext`, `DataFrame`).
     - `gen_ai_hub` (OpenAI & LangChain proxies) and `ai_core_sdk` deterministic SAP Generative AI Hub shims.
     - `cfenv` / `sap.cf_logging` wired to live `VCAP_SERVICES` and `requests` wired into the Virtual Platform Mesh.
4. **`sap-platform-mesh` — Virtual SAP Business AI Platform Mesh**
   - Composes AppRouter + XSUAA + Destination Service + CAP Node.js + Python AI/HANA + ABAP Cloud OData V4 endpoints over an in-memory Virtual HTTP Bus with step-by-step trace inspection.
5. **`sap-platform-wasm` & `bins/sap-platform-mcp`**
   - Browser WebAssembly JSON facade (`wasm32-unknown-unknown`, strict CSP `'wasm-unsafe-eval'`, zero COOP/COEP `SharedArrayBuffer` requirement) and stateless pure-Rust **MCP server for SAP platform** (`--stdio`, local HTTP, `--stateless`).

## Hard Engineering Rules
- `#![forbid(unsafe_code)]` on all core Rust crates (`wasm-bindgen` FFI boundary isolated to `sap-platform-wasm/src/wasm.rs`).
- Zero C/OpenSSL/SQLite native dependencies — compiles cleanly to `wasm32-unknown-unknown` and static `x86_64-unknown-linux-musl`.
- Hard compile-time fuel, heap, workspace file/byte, console, and DB row ceilings (`publish = false`).
