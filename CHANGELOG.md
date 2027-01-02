# Changelog

All notable changes to `sap-platform-playgrounds-rs` are documented in this file.

## [0.2.2] - 2027-01-02

### Added (SAP HANA Cloud + CAP Full-Stack Mission Parity)
- **Core Highlighter (`sap-playground-core`):**
  - Added `"sql"` (SQL / SQLScript for `.sql`, `.hdbprocedure`, `.hdbview`) and `"xml"` (`.xml`, `.hdbcalculationview`, `.edmx`) syntax highlighters.
- **CAP (`sap-cap-playground`) & WASM (`sap-platform-wasm`):**
  - Auto-registered and seeded built-in `@sap/cds/common` and `@sap/cds-common-content` code-list entities (`sap.common.Countries`, `sap.common.Currencies`, `sap.common.Languages`) with `$expand` support and custom CDS type-alias preservation during CSV import.
  - Implemented row-level `@restrict` `where` predicate enforcement (`=`, `!=`, `<>`, `>`, `<`, `>=`, `<=`, `LIKE`, `IN`, `IS [NOT] NULL`, `AND`/`OR`/`NOT`, `$user`/`$user.id`, and escaped CDS single quotes `''`).
  - Added multi-table `Calculation:JoinView` execution for `.hdbcalculationview` artifacts (`DataSource` → `JoinView` → `ProjectionView` → `logicalModel`) over in-memory tables.
  - Added `.hdbprocedure` SQLScript parsing (deterministic `SQLSCRIPT_SYNC:SLEEP_SECONDS(n)` simulation and `SELECT` procedures) and raw SQL `SELECT ... WHERE ... LIKE ...` / `CALL "proc"()` support in `cds.run(sql, params)` and `eval_cap_repl`.
  - Added `to_xsuaa_json()` (`xsuaaJson` in `compileCapCdsJson`) generating `xs-security.json` from custom `@requires`/`@restrict` roles.
- **Platform Simulator (`sap-platform-sim`) & Virtual Mesh (`sap-platform-mesh`):**
  - Added `cf update-service` (SAP HANA Cloud IP allowlist, Cloud Foundry org/space instance mapping, `serviceStopped` stop/start lifecycle) and rich `cf service` status output.
  - Added `btp create/assign/add/list security/role-collection` mutating in-memory subaccount role collections.
  - Added simulated `cds` (`init`, `build`, `compile --to xsuaa`, `bind -2`, `bind --exec`, `watch`, `--version`), `npm` (`install`/`add` with deprecated `--save` Clean-Core warning), and stateful `git` (`init`, `status`, `add`, `commit`, `log`) CLI commands.
  - Added `hana-cli inspectView -v <VIEW> -o cds` and workspace-aware `hana-cli` `tables`, `views`, `procedures`, and `querySimple` (`LIKE`, `AND`/`OR`).
  - Added AppRouter `logout` (`logoutEndpoint`/`logoutPage` `302` redirect), built-in `sap-approuter-userapi` Mesh handler (`/user-api/attributes` and `/user-api/currentUser` from minted persona JWT claims), and default `srv-api` destination resolution.

## [0.2.1] - 2027-01-01

### Security & Hardening
- **CAP OData V4 `$batch` guards:** Rejected nested `$batch` recursion (`HTTP 400`, `BATCH_NESTED_NOT_ALLOWED`), capped sub-requests at `50`, and charged `100` fuel units per sub-request.
- **Python Notebook sandbox limits:** Enforced `MAX_NOTEBOOK_CELLS = 200` and validated combined `files + cells` byte size against `MAX_WORKSPACE_SOURCE_BYTES` (`512 KiB`) pre-execution.
- **Platform CLI bounds:** Propagated `validate_workspace` errors, capped history replay (`250`) and command steps (`500`), capped `jq` nesting depth (`32`) and output size (`128 KiB`), and eliminated duplicate `$ <cmd>` echo lines in `run_cli_session`.

### Added (CodeJam Execution Parity)
- **CAP (`sap-cap-playground`):**
  - CDS `context { ... }` blocks, contextual keyword field names (`service : Association to ...`), `define type X : Association to`, `annotate Entity:element`, `@UI.LineItem: { $value: [...] }`, and OData V2 `/v2/` aliases & `callFunction`.
  - OpenAPI 3.x **YAML** support in `cds import`.
  - CAP JS VM named ESM `export { ... }`, multi-file relative ESM/CJS imports (`import * as ...`), exponentiation `**`, tagged template literals (`` c`.*` ``), TypeScript `.ts` type-stripping, CAP 9/10 `new cds.test.Test` + `node:test`, and shims for `@sap-ai-sdk/rpt`, `@langchain/textsplitters`, `TextLoader`, Node `path`, and `dotenv`.
- **Python (`sap-python-playground`):**
  - IPython magics (`%run` sibling `.ipynb`/`.py`, `%matplotlib`, `%env`, `!pip`), `async def`/`await`, multi-arg subscripts (`Literal["a", "b"]`), `from mod import *`, virtual FS `open()`, `__import__`, `typing`, and stdlib shims (`configparser`, `pathlib`, `warnings`, `importlib`, `base64`, `yaml`, `IPython.display`, `scipy.spatial.distance`).
  - **`gen_ai_hub.orchestration_v2`**, `langchain_hana.HanaDB`, `PyPDFDirectoryLoader`, `RetrievalQA`, `crewai.Process`.
  - Real `hana_ml` paths (`UnifiedClassification`, `Imputer`, `EDAVisualizer`, `TreeModelDebriefing`, `ModelStorage`, `Settings`) + seeded `TITANIC.DATA_LABELED` and `SELECT NOW() FROM DUMMY`.
- **Platform Simulator (`sap-platform-sim`):**
  - Shell `export`/`$VAR`/`$(...)`, `>` & `>>` VFS redirection, `2>/dev/null`, inline `#` comments, positional-file `jq`, Unix text builtins (`grep`, `sed`, `cut`, `head`, `tail`, `wc`, `jwt`, `tr`).
  - `cf create-service-key` / `service-key`, full `btp` targets (`available-region`, `environment-instance`, `subscription`, `directory`, `security/*`, `services/*`, `trial` alias), CIS directory/assignment endpoints, and extended `hana-cli` (`connect`, `schemas`, `views`, `healthCheck`, `import`, `export`).

## [0.2.0] - 2027-01-01

### Added
- **CAP v0.2.0:** CDS `view ... as select from` (CXL `case when`, calculated expressions, paths, aggregates, `mixin`), `enum`, `localized` (`_texts`), `virtual`, `Vector(n)` + `COSINE_SIMILARITY`, `.hdbview`/`.hdbcalculationview`, `cds import` (EDMX/OpenAPI JSON), async messaging (`this.emit`/`messaging.on`), `cds.test()`, `cds repl`, `@sap-ai-sdk/orchestration` (PII masking & content filters), `@sap-ai-sdk/langchain`, and `@sap-cloud-sdk/http-client`.
- **Python v0.2.0:** Pure-Rust **SAP HANA Cloud Knowledge Graph** (RDF + SPARQL 1.1 via `SYS.SPARQL_EXECUTE` & `SPARQL_TABLE`), `hana_ml` (`UnifiedReport`, `train_test_split`, `RDTClassifier`, `HybridGradientBoostingClassifier`, `pandas`/`numpy`), `gen_ai_hub.orchestration`, **CrewAI**, **LangGraph**, **LiteLLM**, **SAP RPT-1**, **A2A** `AgentCard`, and stateful Jupyter Notebook Kernel (`.ipynb` + rich tables & chart specs).
- **Platform Simulator & Mesh v0.2.0:** Built-in `jq`, `btp --format json`, CIS REST APIs + `curl`, Kyma `kubectl`, active CloudEvents v1.0 `aem` broker, `hana-cli`, stateful `PlatformCliSession` with `Tab` autocomplete, Active Event Mesh real-time vector grounding pipeline, **MCP Gateway** (`tools/list`/`tools/call`), and **A2A** `/.well-known/agent.json`.
- **WASM & MCP:** Expanded to **14** WASM exports, **14** CodeJam-aligned starters, and **16** MCP server tools.

## [0.1.0] - 2027-01-01

### Added
- Initial pure-Rust **SAP Business AI Platform** multi-runtime WebAssembly playground workspace (`sap-playground-core`, `sap-cap-playground`, `sap-python-playground`, `sap-platform-sim`, `sap-platform-mesh`, `sap-platform-wasm`, and stateless `sap-platform-mcp`).
