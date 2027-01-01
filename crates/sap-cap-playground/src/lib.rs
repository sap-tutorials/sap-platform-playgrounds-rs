//! Pure-Rust SAP CAP (Cloud Application Programming Model) Node.js Engine for the
//! SAP Business AI Platform WebAssembly Playground.
//!
//! Zero OS/FS/network/C dependencies (`#![forbid(unsafe_code)]`), deterministic fuel-capped
//! JavaScript handler execution, full CDS parser/CSN/SQLite/SAP HANA Cloud DDL/OData V4 EDMX
//! compiler, in-memory CQL database, and OData V4 HTTP + RBAC router.

#![forbid(unsafe_code)]

pub mod cds_import;
pub mod cds_parser;
pub mod db;
pub mod hdb_artifacts;
pub mod js_vm;
pub mod odata;

pub use cds_import::{CapImportResult, import_external_service};
pub use cds_parser::{
    ActionKind, CdsAction, CdsAspect, CdsBinOp, CdsEntity, CdsEvent, CdsExpr, CdsField, CdsModel,
    CdsParam, CdsReturnType, CdsService, CdsTypeDef, CdsUnaryOp, CdsViewColumn, CdsViewDef,
    lint_cap_workspace, parse_cds_expr_str, parse_cds_workspace,
};
pub use db::{
    CapDatabase, CqlSelect, DbError, FilterExpr, OrderBy, TableData, UpdateOp, evaluate_cds_expr,
    parse_vector_value,
};
pub use hdb_artifacts::{
    HdbArtifact, HdbArtifactKind, HdbColumn, parse_hdb_artifacts, parse_hdbcalculationview,
    parse_hdbview,
};
pub use js_vm::{JsError, JsProgram, TestCaseOutcome, parse_js_handler};
pub use odata::{dispatch_odata_request, dispatch_odata_request_with_events, parse_odata_filter};

use js_vm::CapJsSession;
use sap_playground_core::diagnostics::ConsoleBuffer;
use sap_playground_core::{
    CloudEvent, ConsoleEntry, DiagnosticSeverity, FuelMeter, PlaygroundDiagnostic, RuntimeContext,
    VirtualHttpRequest, VirtualHttpResponse, VirtualMeshHandler, WorkspaceFile, validate_workspace,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MountedServiceInfo {
    pub name: String,
    pub path: String,
    pub entity_sets: Vec<String>,
    pub actions: Vec<String>,
    pub functions: Vec<String>,
    pub edmx_metadata: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapCompileResult {
    pub ok: bool,
    pub model: CdsModel,
    pub csn: Value,
    pub sqlite_ddl: String,
    pub hana_ddl: String,
    pub services: Vec<MountedServiceInfo>,
    pub diagnostics: Vec<PlaygroundDiagnostic>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapRunResult {
    pub ok: bool,
    pub response: VirtualHttpResponse,
    pub diagnostics: Vec<PlaygroundDiagnostic>,
    pub console: Vec<ConsoleEntry>,
    #[serde(default)]
    pub emitted_events: Vec<CloudEvent>,
    pub fuel_used: u64,
    pub fuel_limit: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csn: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sqlite_ddl: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hana_ddl: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapTestCaseResult {
    pub suite: String,
    pub name: String,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapTestSuiteResult {
    pub ok: bool,
    pub test_file: String,
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub cases: Vec<CapTestCaseResult>,
    pub console: Vec<ConsoleEntry>,
    pub diagnostics: Vec<PlaygroundDiagnostic>,
    pub fuel_used: u64,
    pub fuel_limit: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapReplResult {
    pub ok: bool,
    pub value: Value,
    pub formatted: String,
    pub console: Vec<ConsoleEntry>,
    pub diagnostics: Vec<PlaygroundDiagnostic>,
    #[serde(default)]
    pub emitted_events: Vec<CloudEvent>,
    pub fuel_used: u64,
    pub fuel_limit: u64,
}

/// Stateful, reusable CAP workspace runtime (compiled CDS model + parsed JS handler ASTs +
/// live in-memory `CapDatabase`). Can handle multiple sequential HTTP requests in
/// `sap-platform-mesh` without recompiling the workspace.
#[derive(Debug, Clone)]
pub struct CapWorkspaceRuntime {
    compile_result: CapCompileResult,
    js_bindings: BTreeMap<String, Vec<JsProgram>>,
    db: CapDatabase,
}

impl CapWorkspaceRuntime {
    /// Compile a CAP workspace (`.cds`, `.js`/`.mjs`, `.csv`, `package.json`, `.cdsrc.json`)
    /// into a live, queryable runtime.
    pub fn compile(files: &[WorkspaceFile]) -> Self {
        let mut diagnostics = Vec::new();

        if let Err(err) = validate_workspace(files) {
            diagnostics.push(PlaygroundDiagnostic {
                code: "SANDBOX_LIMIT".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: err.to_string(),
                file: String::new(),
                line: 1,
                column: 1,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
            let empty_model = CdsModel::default();
            let compile_result = CapCompileResult {
                ok: false,
                csn: empty_model.to_csn_json(),
                sqlite_ddl: String::new(),
                hana_ddl: String::new(),
                services: Vec::new(),
                model: empty_model,
                diagnostics,
            };
            return Self {
                compile_result,
                js_bindings: BTreeMap::new(),
                db: CapDatabase::default(),
            };
        }

        // 1. Parse CDS files
        let (model, cds_diags) = parse_cds_workspace(files);
        diagnostics.extend(cds_diags);

        // 2. Run CAP 10 Clean-Core Linter
        diagnostics.extend(lint_cap_workspace(files));

        // 3. Parse JS/TS handlers and helper modules, and bind handlers to services
        let mut parsed_programs = Vec::new();
        for file in files {
            let lower = file.name.to_ascii_lowercase();
            let is_test_file = lower.starts_with("test/")
                || lower.ends_with(".test.js")
                || lower.ends_with(".spec.js")
                || lower.ends_with(".test.mjs")
                || lower.ends_with(".test.ts")
                || lower.ends_with(".spec.ts");
            let is_dts = lower.ends_with(".d.ts");
            if (lower.ends_with(".js") || lower.ends_with(".mjs") || lower.ends_with(".ts"))
                && !is_test_file
                && !is_dts
            {
                match parse_js_handler(&file.content, &file.name) {
                    Ok(prog) => parsed_programs.push(prog),
                    Err(diag) => diagnostics.push(*diag),
                }
            }
        }
        let js_bindings = bind_js_programs_to_services(&model, parsed_programs);

        // 4. Initialize in-memory database from CSV files & Bookshop seed data
        let db = match CapDatabase::from_workspace(files, &model) {
            Ok(db) => db,
            Err(err) => {
                diagnostics.push(PlaygroundDiagnostic {
                    code: "CAP_DB_INIT_ERROR".to_owned(),
                    severity: DiagnosticSeverity::Error,
                    message: err.to_string(),
                    file: String::new(),
                    line: 1,
                    column: 1,
                    end_line: None,
                    end_column: None,
                    quick_fix: None,
                });
                CapDatabase::default()
            }
        };

        // 5. Generate artifacts
        let csn = model.to_csn_json();
        let sqlite_ddl = model.to_sqlite_ddl();
        let hana_ddl = model.to_hana_ddl();
        let services = model
            .services
            .values()
            .map(|s| MountedServiceInfo {
                name: s.name.clone(),
                path: s.path.clone(),
                entity_sets: s.entities.iter().map(|e| e.short_name.clone()).collect(),
                actions: s
                    .actions
                    .iter()
                    .filter(|a| a.kind == ActionKind::Action)
                    .map(|a| a.name.clone())
                    .collect(),
                functions: s
                    .actions
                    .iter()
                    .filter(|a| a.kind == ActionKind::Function)
                    .map(|a| a.name.clone())
                    .collect(),
                edmx_metadata: model.to_odata_edmx(&s.name),
            })
            .collect();

        let has_errors = diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Error);

        let compile_result = CapCompileResult {
            ok: !has_errors,
            model,
            csn,
            sqlite_ddl,
            hana_ddl,
            services,
            diagnostics,
        };

        Self {
            compile_result,
            js_bindings,
            db,
        }
    }

    pub fn compile_result(&self) -> &CapCompileResult {
        &self.compile_result
    }

    pub fn model(&self) -> &CdsModel {
        &self.compile_result.model
    }

    pub fn db(&self) -> &CapDatabase {
        &self.db
    }

    pub fn db_mut(&mut self) -> &mut CapDatabase {
        &mut self.db
    }

    /// Execute one OData V4 `VirtualHttpRequest` against this stateful CAP runtime.
    pub fn handle_request(
        &mut self,
        req: VirtualHttpRequest,
        ctx: &RuntimeContext,
        mesh: Option<&mut dyn VirtualMeshHandler>,
    ) -> CapRunResult {
        let fuel_limit = ctx.effective_fuel();
        let mut fuel = FuelMeter::new(fuel_limit);
        let mut console = ConsoleBuffer::default();

        if !self.compile_result.ok {
            let err_msg = self
                .compile_result
                .diagnostics
                .iter()
                .find(|d| d.severity == DiagnosticSeverity::Error)
                .map(|d| format!("{}: {}", d.code, d.message))
                .unwrap_or_else(|| "CAP workspace compilation failed".to_owned());
            return CapRunResult {
                ok: false,
                response: VirtualHttpResponse::error(500, "CAP_COMPILE_ERROR", err_msg),
                diagnostics: self.compile_result.diagnostics.clone(),
                console: console.into_entries(),
                emitted_events: Vec::new(),
                fuel_used: fuel.used(),
                fuel_limit: fuel.limit(),
                csn: Some(self.compile_result.csn.clone()),
                sqlite_ddl: Some(self.compile_result.sqlite_ddl.clone()),
                hana_ddl: Some(self.compile_result.hana_ddl.clone()),
            };
        }

        let mut emitted_events = Vec::new();
        let response = dispatch_odata_request_with_events(
            &self.compile_result.model,
            &self.js_bindings,
            &mut self.db,
            &req,
            ctx,
            &mut fuel,
            &mut console,
            mesh,
            &mut emitted_events,
            0,
        );

        let ok = response.status < 500;
        CapRunResult {
            ok,
            response,
            diagnostics: self.compile_result.diagnostics.clone(),
            console: console.into_entries(),
            emitted_events,
            fuel_used: fuel.used(),
            fuel_limit: fuel.limit(),
            csn: Some(self.compile_result.csn.clone()),
            sqlite_ddl: Some(self.compile_result.sqlite_ddl.clone()),
            hana_ddl: Some(self.compile_result.hana_ddl.clone()),
        }
    }
}

/// Compile a CAP workspace and return CSN, SQLite DDL, SAP HANA Cloud DDL, EDMX metadata, and diagnostics.
pub fn compile_cap_workspace(files: &[WorkspaceFile]) -> CapCompileResult {
    CapWorkspaceRuntime::compile(files).compile_result
}

/// One-shot compile + execute a single OData V4 HTTP request against a CAP workspace.
pub fn run_cap_request(
    files: &[WorkspaceFile],
    req: VirtualHttpRequest,
    ctx: &RuntimeContext,
    mesh: Option<&mut dyn VirtualMeshHandler>,
) -> CapRunResult {
    let mut rt = CapWorkspaceRuntime::compile(files);
    rt.handle_request(req, ctx, mesh)
}

/// Execute a `cds.test()` suite (`test/*.test.js`) against a compiled CAP workspace.
pub fn run_cap_tests(
    files: &[WorkspaceFile],
    test_file: &str,
    ctx: &RuntimeContext,
    mesh: Option<&mut dyn VirtualMeshHandler>,
) -> CapTestSuiteResult {
    let fuel_limit = ctx.effective_fuel();
    let mut fuel = FuelMeter::new(fuel_limit);
    let mut console = ConsoleBuffer::default();
    let mut rt = CapWorkspaceRuntime::compile(files);
    let mut diagnostics = rt.compile_result.diagnostics.clone();

    if !rt.compile_result.ok {
        return CapTestSuiteResult {
            ok: false,
            test_file: test_file.to_owned(),
            total: 0,
            passed: 0,
            failed: 0,
            cases: Vec::new(),
            console: console.into_entries(),
            diagnostics,
            fuel_used: fuel.used(),
            fuel_limit: fuel.limit(),
        };
    }

    let found_file = if test_file.trim().is_empty() {
        files.iter().find(|f| {
            let l = f.name.to_ascii_lowercase();
            l.starts_with("test/")
                && (l.ends_with(".test.js")
                    || l.ends_with(".test.mjs")
                    || l.ends_with(".test.ts")
                    || l.ends_with(".js")
                    || l.ends_with(".mjs")
                    || l.ends_with(".ts"))
                || l.ends_with(".test.js")
                || l.ends_with(".test.mjs")
                || l.ends_with(".test.ts")
        })
    } else {
        files
            .iter()
            .find(|f| f.name == test_file || f.name.eq_ignore_ascii_case(test_file))
    };

    let Some(tf) = found_file else {
        diagnostics.push(PlaygroundDiagnostic {
            code: "CAP_TEST_FILE_NOT_FOUND".to_owned(),
            severity: DiagnosticSeverity::Error,
            message: format!(
                "CAP test file '{test_file}' not found in workspace on SAP Business AI Platform"
            ),
            file: test_file.to_owned(),
            line: 1,
            column: 1,
            end_line: None,
            end_column: None,
            quick_fix: None,
        });
        return CapTestSuiteResult {
            ok: false,
            test_file: test_file.to_owned(),
            total: 0,
            passed: 0,
            failed: 0,
            cases: Vec::new(),
            console: console.into_entries(),
            diagnostics,
            fuel_used: fuel.used(),
            fuel_limit: fuel.limit(),
        };
    };

    let test_prog = match parse_js_handler(&tf.content, &tf.name) {
        Ok(p) => p,
        Err(diag) => {
            diagnostics.push(*diag);
            return CapTestSuiteResult {
                ok: false,
                test_file: tf.name.clone(),
                total: 0,
                passed: 0,
                failed: 0,
                cases: Vec::new(),
                console: console.into_entries(),
                diagnostics,
                fuel_used: fuel.used(),
                fuel_limit: fuel.limit(),
            };
        }
    };

    match CapJsSession::run_test_program(
        &test_prog,
        &rt.js_bindings,
        &mut rt.db,
        &rt.compile_result.model,
        &mut fuel,
        &mut console,
        ctx,
        mesh,
    ) {
        Ok(outcomes) => {
            let cases: Vec<CapTestCaseResult> = outcomes
                .into_iter()
                .map(|o| CapTestCaseResult {
                    suite: o.suite,
                    name: o.name,
                    passed: o.passed,
                    error: o.error,
                })
                .collect();
            let total = cases.len();
            let passed = cases.iter().filter(|c| c.passed).count();
            let failed = total - passed;
            CapTestSuiteResult {
                ok: failed == 0 && total > 0,
                test_file: tf.name.clone(),
                total,
                passed,
                failed,
                cases,
                console: console.into_entries(),
                diagnostics,
                fuel_used: fuel.used(),
                fuel_limit: fuel.limit(),
            }
        }
        Err(err) => {
            diagnostics.push(PlaygroundDiagnostic {
                code: "CAP_TEST_RUNTIME_ERROR".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: err.to_string(),
                file: tf.name.clone(),
                line: 1,
                column: 1,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
            CapTestSuiteResult {
                ok: false,
                test_file: tf.name.clone(),
                total: 0,
                passed: 0,
                failed: 1,
                cases: Vec::new(),
                console: console.into_entries(),
                diagnostics,
                fuel_used: fuel.used(),
                fuel_limit: fuel.limit(),
            }
        }
    }
}

/// Evaluate a stateful `cds repl` line (replaying prior `history` lines) against a CAP workspace.
pub fn eval_cap_repl(
    files: &[WorkspaceFile],
    history: &[String],
    line: &str,
    ctx: &RuntimeContext,
    mesh: Option<&mut dyn VirtualMeshHandler>,
) -> CapReplResult {
    let fuel_limit = ctx.effective_fuel();
    let mut fuel = FuelMeter::new(fuel_limit);
    let mut console = ConsoleBuffer::default();
    let mut rt = CapWorkspaceRuntime::compile(files);
    let mut diagnostics = rt.compile_result.diagnostics.clone();

    if !rt.compile_result.ok {
        return CapReplResult {
            ok: false,
            value: Value::Null,
            formatted: "CAP workspace compilation failed".to_owned(),
            console: console.into_entries(),
            diagnostics,
            emitted_events: Vec::new(),
            fuel_used: fuel.used(),
            fuel_limit: fuel.limit(),
        };
    }

    let mut history_progs = Vec::with_capacity(history.len());
    for (idx, hline) in history.iter().enumerate() {
        if hline.trim().is_empty() {
            continue;
        }
        match parse_js_handler(hline, &format!("<repl-history-{}>", idx + 1)) {
            Ok(p) => history_progs.push(p),
            Err(diag) => {
                let msg = diag.message.clone();
                diagnostics.push(*diag);
                return CapReplResult {
                    ok: false,
                    value: Value::Null,
                    formatted: msg,
                    console: console.into_entries(),
                    diagnostics,
                    emitted_events: Vec::new(),
                    fuel_used: fuel.used(),
                    fuel_limit: fuel.limit(),
                };
            }
        }
    }

    let line_prog = match parse_js_handler(line, "<repl>") {
        Ok(p) => p,
        Err(diag) => {
            let msg = diag.message.clone();
            diagnostics.push(*diag);
            return CapReplResult {
                ok: false,
                value: Value::Null,
                formatted: msg,
                console: console.into_entries(),
                diagnostics,
                emitted_events: Vec::new(),
                fuel_used: fuel.used(),
                fuel_limit: fuel.limit(),
            };
        }
    };

    match CapJsSession::eval_repl(
        &history_progs,
        &line_prog,
        &rt.js_bindings,
        &mut rt.db,
        &rt.compile_result.model,
        &mut fuel,
        &mut console,
        ctx,
        mesh,
    ) {
        Ok((value, formatted, emitted_events)) => CapReplResult {
            ok: true,
            value,
            formatted,
            console: console.into_entries(),
            diagnostics,
            emitted_events,
            fuel_used: fuel.used(),
            fuel_limit: fuel.limit(),
        },
        Err(err) => {
            let msg = err.to_string();
            diagnostics.push(PlaygroundDiagnostic {
                code: "CAP_REPL_ERROR".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: msg.clone(),
                file: "<repl>".to_owned(),
                line: 1,
                column: 1,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
            CapReplResult {
                ok: false,
                value: Value::Null,
                formatted: msg,
                console: console.into_entries(),
                diagnostics,
                emitted_events: Vec::new(),
                fuel_used: fuel.used(),
                fuel_limit: fuel.limit(),
            }
        }
    }
}

fn bind_js_programs_to_services(
    model: &CdsModel,
    programs: Vec<JsProgram>,
) -> BTreeMap<String, Vec<JsProgram>> {
    let mut bindings: BTreeMap<String, Vec<JsProgram>> = BTreeMap::new();
    let single_service = if model.services.len() == 1 {
        model.services.keys().next().cloned()
    } else {
        None
    };

    // Preserve all parsed workspace programs for fast relative module imports
    if !programs.is_empty() {
        bindings.insert("__workspace_modules__".to_owned(), programs.clone());
    }

    let mut unmatched = Vec::new();

    for prog in programs {
        let js_stem = strip_ext(&prog.file_name);
        let js_base = prog
            .file_name
            .rsplit('/')
            .next()
            .unwrap_or(&prog.file_name)
            .to_ascii_lowercase();

        if js_base == "server.js" || js_base == "server.mjs" || js_base == "server.ts" {
            for svc_name in model.services.keys() {
                bindings
                    .entry(svc_name.clone())
                    .or_default()
                    .push(prog.clone());
            }
            continue;
        }

        let mut matched_any = false;
        for svc in model.services.values() {
            let cds_stem = strip_ext(&svc.source_file);
            let same_stem = !cds_stem.is_empty() && cds_stem.eq_ignore_ascii_case(js_stem);
            let class_match = prog.exported_class_name.as_deref().is_some_and(|c| {
                c.eq_ignore_ascii_case(&svc.name) || c.eq_ignore_ascii_case(&svc.short_name)
            });
            let norm_js = normalize_ident(js_stem.rsplit('/').next().unwrap_or(js_stem));
            let norm_svc = normalize_ident(&svc.short_name);
            let slug_svc = normalize_ident(&cds_parser::service_slug(&svc.short_name));
            let name_match = !norm_js.is_empty() && (norm_js == norm_svc || norm_js == slug_svc);

            if same_stem || class_match || name_match {
                bindings
                    .entry(svc.name.clone())
                    .or_default()
                    .push(prog.clone());
                matched_any = true;
            }
        }

        if !matched_any {
            unmatched.push(prog);
        }
    }

    // Fall back to binding unmatched handler files only if the single service has no matched handler yet
    if let Some(only_svc) = &single_service
        && bindings.get(only_svc).is_none_or(Vec::is_empty)
    {
        for prog in unmatched {
            bindings.entry(only_svc.clone()).or_default().push(prog);
        }
    }

    bindings
}

fn strip_ext(path: &str) -> &str {
    match path.rfind('.') {
        Some(idx) => &path[..idx],
        None => path,
    }
}

fn normalize_ident(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

// ---------------------------------------------------------------------------
// Comprehensive Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn wf(name: &str, content: &str) -> WorkspaceFile {
        WorkspaceFile {
            name: name.to_owned(),
            lang: None,
            content: content.to_owned(),
        }
    }

    fn bookshop_schema() -> WorkspaceFile {
        wf(
            "db/schema.cds",
            r#"
namespace my.bookshop;
using { cuid, managed, Currency } from '@sap/cds/common';

entity Authors : managed {
  key ID  : Integer;
  name    : String(111) @assert.notNull;
  country : String(3);
  books   : Association to many Books on books.author = $self;
}

entity Books : managed {
  key ID   : Integer;
  title    : String(111) @assert.notNull;
  descr    : String(500);
  author   : Association to Authors;
  stock    : Integer default 0 @assert.range: [0, 10000];
  price    : Decimal(9,2);
  currency : Currency;
}

entity Orders : cuid, managed {
  book     : Association to Books;
  quantity : Integer @assert.notNull @assert.range: [1, 100];
  buyer    : String(111);
  total    : Decimal(9,2);
}
"#,
        )
    }

    fn catalog_service_cds() -> WorkspaceFile {
        wf(
            "srv/cat-service.cds",
            r#"
using { my.bookshop as my } from '../db/schema';

service CatalogService @(path:'/odata/v4/catalog') {
  entity Books as projection on my.Books;
  @readonly entity Authors as projection on my.Authors;
  entity Orders as projection on my.Orders;

  action submitOrder(book: Integer, quantity: Integer) returns { stock: Integer };
  function getTopBooks(limit: Integer) returns array of Books;
}
"#,
        )
    }

    fn catalog_service_js() -> WorkspaceFile {
        wf(
            "srv/cat-service.js",
            r#"
const cds = require('@sap/cds');

module.exports = cds.service.impl(async function() {
  const { Books, Orders } = this.entities;

  this.after('READ', 'Books', (each) => {
    if (each.stock > 111) {
      each.title += ' -- 11% discount!';
    }
  });

  this.on('submitOrder', async (req) => {
    const { book, quantity } = req.data;
    if (!quantity || quantity < 1) {
      return req.reject(400, 'Order quantity must be at least 1');
    }
    const found = await SELECT.one.from(Books).where({ ID: book });
    if (!found) {
      return req.reject(404, `Book ${book} not found`);
    }
    if (quantity > found.stock) {
      return req.reject(400, `Insufficient stock: ${quantity} exceeds available ${found.stock}`);
    }
    await UPDATE(Books).set({ stock: { '-=': quantity } }).where({ ID: book });
    const total = Math.round(found.price * quantity * 100) / 100;
    await INSERT.into(Orders).entries({
      book_ID: book,
      quantity,
      buyer: req.user.id,
      total
    });
    const updated = await SELECT.one.from(Books).where({ ID: book });
    console.log(`Ordered ${quantity}x ${found.title}, remaining stock=${updated.stock}`);
    return { stock: updated.stock };
  });

  this.on('getTopBooks', async (req) => {
    const limit = req.data.limit || 2;
    return await SELECT.from(Books).orderBy('stock desc').limit(limit);
  });
});
"#,
        )
    }

    #[test]
    fn test_cds_parse_csn_ddl_and_odata_metadata() {
        let files = vec![bookshop_schema(), catalog_service_cds()];
        let compiled = compile_cap_workspace(&files);
        assert!(compiled.ok, "diagnostics: {:?}", compiled.diagnostics);

        // CSN JSON check
        let defs = compiled.csn["definitions"].as_object().unwrap();
        assert!(defs.contains_key("my.bookshop.Books"));
        assert!(defs.contains_key("my.bookshop.Authors"));
        assert!(defs.contains_key("my.bookshop.Orders"));
        assert!(defs.contains_key("CatalogService"));
        assert!(defs.contains_key("CatalogService.Books"));
        // Orders inherited `cuid` (`ID: cds.UUID`) and `managed` (`createdAt`)
        let order_elems = defs["my.bookshop.Orders"]["elements"].as_object().unwrap();
        assert_eq!(order_elems["ID"]["type"], "cds.UUID");
        assert!(order_elems.contains_key("createdAt"));

        // SQLite DDL check
        assert!(
            compiled
                .sqlite_ddl
                .contains("CREATE TABLE my_bookshop_Books")
        );
        assert!(compiled.sqlite_ddl.contains("author_ID INTEGER"));
        assert!(compiled.sqlite_ddl.contains("currency_code VARCHAR(3)"));
        assert!(compiled.sqlite_ddl.contains("PRIMARY KEY (ID)"));

        // SAP HANA Cloud DDL check
        assert!(
            compiled
                .hana_ddl
                .contains("CREATE COLUMN TABLE \"MY_BOOKSHOP_BOOKS\"")
        );
        assert!(compiled.hana_ddl.contains("NVARCHAR(111)"));
        assert!(compiled.hana_ddl.contains("DECIMAL(9,2)"));
        assert!(compiled.hana_ddl.contains("TIMESTAMP"));

        // OData V4 $metadata EDMX check
        let edmx = compiled.model.to_odata_edmx("CatalogService");
        assert!(edmx.contains("<edmx:Edmx Version=\"4.0\""));
        assert!(edmx.contains("<EntitySet Name=\"Books\" EntityType=\"CatalogService.Books\"/>"));
        assert!(edmx.contains("<EntityType Name=\"Books\">"));
        assert!(edmx.contains("<PropertyRef Name=\"ID\"/>"));
        assert!(
            edmx.contains("<NavigationProperty Name=\"author\" Type=\"CatalogService.Authors\"/>")
        );
        assert!(edmx.contains("<Action Name=\"submitOrder\" IsBound=\"false\">"));
        assert!(edmx.contains("<Function Name=\"getTopBooks\" IsBound=\"false\">"));
        assert!(edmx.contains("<ActionImport Name=\"submitOrder\""));
    }

    #[test]
    fn test_csv_loading_and_odata_query_options() {
        let csv_books = wf(
            "db/data/my.bookshop-Books.csv",
            "ID;title;descr;author_ID;stock;price;currency_code\n\
             1;Alpha Book;First adventure;101;50;19.99;EUR\n\
             2;Beta Guide;Cloud guide;107;200;29.50;USD\n\
             3;Gamma Tales;Mystery novel;101;5;9.99;EUR\n\
             4;Alpha Sequel;Second adventure;150;120;24.00;USD\n",
        );
        let files = vec![bookshop_schema(), catalog_service_cds(), csv_books];
        let ctx = RuntimeContext::default();
        let mut rt = CapWorkspaceRuntime::compile(&files);

        // $filter (contains + gt + and) + $orderby + $select + $count
        let res = rt.handle_request(
            VirtualHttpRequest::get(
                "/odata/v4/catalog/Books?$filter=contains(title,'Alpha') and stock gt 10&$orderby=price desc&$select=ID,title,price&$count=true",
            ),
            &ctx,
            None,
        );
        assert_eq!(res.response.status, 200);
        let json = res.response.json.unwrap();
        assert_eq!(json["@odata.count"], 2);
        let rows = json["value"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["title"], "Alpha Sequel");
        assert_eq!(rows[1]["title"], "Alpha Book");
        assert!(rows[0].get("descr").is_none());

        // $top & $skip & $count
        let paged = rt.handle_request(
            VirtualHttpRequest::get(
                "/odata/v4/catalog/Books?$orderby=ID asc&$skip=1&$top=2&$count=true",
            ),
            &ctx,
            None,
        );
        let pjson = paged.response.json.unwrap();
        assert_eq!(pjson["@odata.count"], 4);
        let prows = pjson["value"].as_array().unwrap();
        assert_eq!(prows.len(), 2);
        assert_eq!(prows[0]["ID"], 2);
        assert_eq!(prows[1]["ID"], 3);

        // $expand=author
        let expanded = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/catalog/Books(1)?$expand=author"),
            &ctx,
            None,
        );
        assert_eq!(expanded.response.status, 200);
        let ejson = expanded.response.json.unwrap();
        assert_eq!(ejson["author"]["name"], "Emily Bronte");

        // $search
        let searched = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/catalog/Books?$search=Mystery"),
            &ctx,
            None,
        );
        let srows = searched.response.json.unwrap()["value"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(srows.len(), 1);
        assert_eq!(srows[0]["ID"], 3);
    }

    #[test]
    fn test_cap_js_handlers_submit_order_and_after_read_discount() {
        let files = vec![
            bookshop_schema(),
            catalog_service_cds(),
            catalog_service_js(),
        ];
        let ctx = RuntimeContext {
            user: Some("alice@sap.example".into()),
            roles: vec!["viewer".into()],
            ..RuntimeContext::default()
        };
        let mut rt = CapWorkspaceRuntime::compile(&files);

        // 1. after('READ', 'Books') enriches books with stock > 111
        let read_res = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/catalog/Books?$orderby=ID asc"),
            &ctx,
            None,
        );
        assert_eq!(read_res.response.status, 200);
        let books = read_res.response.json.unwrap()["value"]
            .as_array()
            .unwrap()
            .clone();
        let wuthering = books.iter().find(|b| b["ID"] == 201).unwrap();
        let raven = books.iter().find(|b| b["ID"] == 251).unwrap();
        assert_eq!(wuthering["title"], "Wuthering Heights");
        assert_eq!(raven["title"], "The Raven -- 11% discount!");

        // 2. POST submitOrder decrements stock from 12 -> 9 and inserts order
        let mut order_req = VirtualHttpRequest::get("/odata/v4/catalog/submitOrder");
        order_req.method = "POST".into();
        order_req.body = Some(json!({ "book": 201, "quantity": 3 }).to_string());
        let order_res = rt.handle_request(order_req, &ctx, None);
        assert_eq!(
            order_res.response.status, 200,
            "body: {}",
            order_res.response.body
        );
        assert_eq!(order_res.response.json.unwrap()["stock"], 9);
        assert!(
            order_res
                .console
                .iter()
                .any(|c| c.text.contains("remaining stock=9"))
        );

        // Verify persisted stock on follow-up GET
        let check_book = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/catalog/Books(201)"),
            &ctx,
            None,
        );
        assert_eq!(check_book.response.json.unwrap()["stock"], 9);

        // 3. POST submitOrder with insufficient stock -> req.reject(400, ...)
        let mut bad_order = VirtualHttpRequest::get("/odata/v4/catalog/submitOrder");
        bad_order.method = "POST".into();
        bad_order.body = Some(json!({ "book": 201, "quantity": 999 }).to_string());
        let bad_res = rt.handle_request(bad_order, &ctx, None);
        assert_eq!(bad_res.response.status, 400);
        assert!(
            bad_res.response.json.unwrap()["error"]["message"]
                .as_str()
                .unwrap()
                .contains("Insufficient stock")
        );

        // 4. GET unbound function getTopBooks(limit=2)
        let fn_res = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/catalog/getTopBooks(limit=2)"),
            &ctx,
            None,
        );
        assert_eq!(fn_res.response.status, 200);
        let top = fn_res.response.json.unwrap()["value"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(top.len(), 2);
        assert_eq!(top[0]["ID"], 252); // stock 555
        assert_eq!(top[1]["ID"], 251); // stock 333
    }

    #[test]
    fn test_rbac_requires_and_restrict_401_403_200() {
        let admin_cds = wf(
            "srv/admin-service.cds",
            r#"
using { my.bookshop as my } from '../db/schema';

service AdminService @(path: '/odata/v4/admin', requires: 'authenticated-user') {
  @restrict: [
    { grant: ['READ'], to: 'viewer' },
    { grant: '*', to: 'admin' }
  ]
  entity Books as projection on my.Books;
}
"#,
        );
        let files = vec![bookshop_schema(), admin_cds];
        let mut rt = CapWorkspaceRuntime::compile(&files);

        // Unauthenticated -> 401
        let anon_ctx = RuntimeContext::default();
        let r401 = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/admin/Books"),
            &anon_ctx,
            None,
        );
        assert_eq!(r401.response.status, 401);

        // Authenticated viewer: GET -> 200, POST -> 403
        let viewer_ctx = RuntimeContext {
            user: Some("viewer@sap.example".into()),
            roles: vec!["viewer".into()],
            ..RuntimeContext::default()
        };
        let r200 = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/admin/Books"),
            &viewer_ctx,
            None,
        );
        assert_eq!(r200.response.status, 200);

        let mut post_req = VirtualHttpRequest::get("/odata/v4/admin/Books");
        post_req.method = "POST".into();
        post_req.body = Some(json!({ "ID": 999, "title": "New Book", "stock": 5 }).to_string());
        let r403 = rt.handle_request(post_req.clone(), &viewer_ctx, None);
        assert_eq!(r403.response.status, 403);

        // Admin: POST -> 201 Created
        let admin_ctx = RuntimeContext {
            user: Some("admin@sap.example".into()),
            roles: vec!["admin".into()],
            ..RuntimeContext::default()
        };
        let r201 = rt.handle_request(post_req, &admin_ctx, None);
        assert_eq!(r201.response.status, 201);
        assert_eq!(r201.response.json.unwrap()["title"], "New Book");
    }

    #[test]
    fn test_cap10_assert_not_null_and_deprecated_flag_linter_with_quickfix() {
        let pkg = wf(
            "package.json",
            r#"{
  "scripts": {
    "start": "cds serve --in-memory",
    "dev": "cds run"
  },
  "cds": {
    "features": {
      "service_level_restrictions": true,
      "compat_assert_not_null": true
    }
  }
}"#,
        );
        let legacy_js = wf(
            "srv/cat-service.js",
            r#"
const cds = require('@sap/cds');
module.exports = async (srv) => {
  srv.on('READ', 'Books', async () => {
    // legacy code
    const code = 'ASSERT_MANDATORY';
    return await db.run('SELECT * FROM Books');
  });
};
"#,
        );
        let files = vec![bookshop_schema(), catalog_service_cds(), pkg, legacy_js];
        let compiled = compile_cap_workspace(&files);

        // Verify all CAP 10 linter rules fired with QuickFix edits and never mention "BTP"
        assert!(
            compiled
                .diagnostics
                .iter()
                .any(|d| d.code == "CAP10_REMOVED_FLAG" && d.quick_fix.is_some())
        );
        assert!(
            compiled
                .diagnostics
                .iter()
                .any(|d| d.code == "CAP10_ASSERT_MANDATORY"
                    && d.quick_fix.as_ref().unwrap().edits[0].replacement == "ASSERT_NOT_NULL")
        );
        assert!(
            compiled
                .diagnostics
                .iter()
                .any(|d| d.code == "CAP10_DEPRECATED_CLI" && d.quick_fix.is_some())
        );
        assert!(
            compiled
                .diagnostics
                .iter()
                .any(|d| d.code == "CAP10_RAW_SQL" && d.quick_fix.is_some())
        );
        for d in &compiled.diagnostics {
            assert!(
                !d.message.contains("BTP"),
                "Found forbidden BTP naming: {}",
                d.message
            );
        }

        // Verify runtime POST missing @assert.notNull field emits ASSERT_NOT_NULL
        let mut rt = CapWorkspaceRuntime::compile(&[bookshop_schema(), catalog_service_cds()]);
        let mut bad_post = VirtualHttpRequest::get("/odata/v4/catalog/Books");
        bad_post.method = "POST".into();
        bad_post.body = Some(json!({ "ID": 555, "stock": 10 }).to_string()); // missing `title`
        let res = rt.handle_request(bad_post, &RuntimeContext::default(), None);
        assert_eq!(res.response.status, 400);
        assert_eq!(
            res.response.json.unwrap()["error"]["code"],
            "ASSERT_NOT_NULL"
        );
    }

    #[test]
    fn test_fuel_limit_halts_infinite_js_loop_deterministically() {
        let infinite_js = wf(
            "srv/cat-service.js",
            r#"
const cds = require('@sap/cds');
module.exports = cds.service.impl(async function() {
  this.on('submitOrder', async () => {
    while (true) {
      let x = 1 + 1;
    }
  });
});
"#,
        );
        let files = vec![bookshop_schema(), catalog_service_cds(), infinite_js];
        let mut req = VirtualHttpRequest::get("/odata/v4/catalog/submitOrder");
        req.method = "POST".into();
        req.body = Some(json!({ "book": 201, "quantity": 1 }).to_string());

        let ctx = RuntimeContext {
            max_fuel: Some(2_000),
            ..RuntimeContext::default()
        };
        let res = run_cap_request(&files, req, &ctx, None);
        assert!(!res.ok);
        assert_eq!(res.response.status, 500);
        assert!(res.response.body.contains("SANDBOX_FUEL_LIMIT"));
        assert!(res.fuel_used > 2_000);
    }

    #[test]
    fn test_esm_class_handler_remote_mesh_and_batch() {
        struct MockAbapMesh;
        impl VirtualMeshHandler for MockAbapMesh {
            fn dispatch(
                &mut self,
                destination_or_url: &str,
                req: VirtualHttpRequest,
            ) -> VirtualHttpResponse {
                assert_eq!(destination_or_url, "abap-flight-rap");
                assert!(req.path.contains("/Flights"));
                VirtualHttpResponse::json_ok(json!({
                    "value": [{ "CARRIER_ID": "LH", "PRICE": 680 }]
                }))
            }
        }

        let esm_js = wf(
            "srv/cat-service.js",
            r#"
import cds from '@sap/cds';

export default class CatalogService extends cds.ApplicationService {
  async init() {
    this.on('getTopBooks', async () => {
      const remote = await cds.connect.to('abap-flight-rap');
      const flights = await remote.get('/odata/v4/ZUI_FLIGHT/Flights');
      return flights.value;
    });
    await super.init();
  }
}
"#,
        );
        let files = vec![bookshop_schema(), catalog_service_cds(), esm_js];
        let mut rt = CapWorkspaceRuntime::compile(&files);
        let mut mesh = MockAbapMesh;
        let ctx = RuntimeContext::default();

        let res = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/catalog/getTopBooks()"),
            &ctx,
            Some(&mut mesh),
        );
        assert_eq!(res.response.status, 200);
        assert_eq!(res.response.json.unwrap()["value"][0]["CARRIER_ID"], "LH");

        // OData V4 JSON $batch
        let mut batch_req = VirtualHttpRequest::get("/odata/v4/catalog/$batch");
        batch_req.method = "POST".into();
        batch_req.body = Some(
            json!({
                "requests": [
                    { "id": "1", "method": "GET", "url": "Books?$top=1" },
                    { "id": "2", "method": "GET", "url": "Authors(101)" }
                ]
            })
            .to_string(),
        );
        let batch_res = rt.handle_request(batch_req, &ctx, None);
        assert_eq!(batch_res.response.status, 200);
        let responses = batch_res.response.json.unwrap()["responses"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["status"], 200);
        assert_eq!(responses[1]["body"]["name"], "Emily Bronte");
    }

    #[test]
    fn test_extend_annotate_bound_actions_patch_delete_and_readonly() {
        let ext_cds = wf(
            "srv/extensions.cds",
            r#"
using { my.bookshop as my } from '../db/schema';

extend entity my.Books with {
  isbn : String(20);
};

annotate my.Books with {
  title @Common.Label: 'Book Title';
};

service ExtendedService @(path: '/odata/v4/ext') {
  entity Books as projection on my.Books actions {
    action applyDiscount(percent: Integer) returns Books;
  };
  @readonly entity Authors as projection on my.Authors;
}
"#,
        );
        let ext_js = wf(
            "srv/extensions.js",
            r#"
const cds = require('@sap/cds');
module.exports = cds.service.impl(async function() {
  const { Books } = this.entities;

  this.before('CREATE', 'Books', (req) => {
    if (!req.data.isbn) {
      req.data.isbn = 'ISBN-AUTO';
    }
    if (req.data.title === 'FORBIDDEN') {
      req.error(400, 'Title is forbidden');
    }
  });

  this.on('applyDiscount', 'Books', async (req) => {
    const id = req.params[0].ID;
    const pct = req.data.percent || 10;
    const book = await SELECT.one.from(Books).where({ ID: id });
    const newPrice = Math.round(book.price * (100 - pct)) / 100;
    await UPDATE(Books).set({ price: newPrice }).where({ ID: id });
    return await SELECT.one.from(Books).where({ ID: id });
  });
});
"#,
        );

        let files = vec![bookshop_schema(), ext_cds, ext_js];
        let mut rt = CapWorkspaceRuntime::compile(&files);
        let ctx = RuntimeContext::default();

        // Check extend & annotate took effect in CSN
        let book_elems = &rt.compile_result().csn["definitions"]["my.bookshop.Books"]["elements"];
        assert_eq!(book_elems["isbn"]["type"], "cds.String");
        assert_eq!(book_elems["title"]["@Common.Label"], "Book Title");

        // Service index, service document, $metadata
        let idx = rt.handle_request(VirtualHttpRequest::get("/"), &ctx, None);
        assert_eq!(idx.response.status, 200);
        assert_eq!(
            idx.response.json.unwrap()["platform"],
            "SAP Business AI Platform"
        );

        let sdoc = rt.handle_request(VirtualHttpRequest::get("/odata/v4/ext/"), &ctx, None);
        assert_eq!(sdoc.response.status, 200);

        let meta = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/ext/$metadata"),
            &ctx,
            None,
        );
        assert_eq!(meta.response.status, 200);
        assert!(
            meta.response
                .body
                .contains("Name=\"applyDiscount\" IsBound=\"true\"")
        );

        // Bound action POST /odata/v4/ext/Books(201)/applyDiscount
        let mut disc = VirtualHttpRequest::get("/odata/v4/ext/Books(201)/applyDiscount");
        disc.method = "POST".into();
        disc.body = Some(json!({ "percent": 50 }).to_string());
        let disc_res = rt.handle_request(disc, &ctx, None);
        assert_eq!(
            disc_res.response.status, 200,
            "body: {}",
            disc_res.response.body
        );
        assert_eq!(disc_res.response.json.unwrap()["price"], 5.56);

        // POST triggers before('CREATE') auto-isbn and @assert.range check
        let mut range_bad = VirtualHttpRequest::get("/odata/v4/ext/Books");
        range_bad.method = "POST".into();
        range_bad.body =
            Some(json!({ "ID": 900, "title": "Huge Stock", "stock": 99999 }).to_string());
        let range_res = rt.handle_request(range_bad, &ctx, None);
        assert_eq!(range_res.response.status, 400);
        assert_eq!(
            range_res.response.json.unwrap()["error"]["code"],
            "ASSERT_RANGE"
        );

        let mut create_ok = VirtualHttpRequest::get("/odata/v4/ext/Books");
        create_ok.method = "POST".into();
        create_ok.body =
            Some(json!({ "ID": 901, "title": "CAP in Rust", "stock": 15 }).to_string());
        let created = rt.handle_request(create_ok, &ctx, None);
        assert_eq!(created.response.status, 201);
        assert_eq!(created.response.json.unwrap()["isbn"], "ISBN-AUTO");

        // PATCH and DELETE on newly created book
        let mut patch = VirtualHttpRequest::get("/odata/v4/ext/Books(901)");
        patch.method = "PATCH".into();
        patch.body = Some(json!({ "stock": 42 }).to_string());
        let patched = rt.handle_request(patch, &ctx, None);
        assert_eq!(patched.response.status, 200);
        assert_eq!(patched.response.json.unwrap()["stock"], 42);

        let mut del = VirtualHttpRequest::get("/odata/v4/ext/Books(901)");
        del.method = "DELETE".into();
        let deleted = rt.handle_request(del, &ctx, None);
        assert_eq!(deleted.response.status, 204);

        let gone = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/ext/Books(901)"),
            &ctx,
            None,
        );
        assert_eq!(gone.response.status, 404);

        // @readonly Authors blocks POST with 405
        let mut ro_post = VirtualHttpRequest::get("/odata/v4/ext/Authors");
        ro_post.method = "POST".into();
        ro_post.body = Some(json!({ "ID": 999, "name": "Nope" }).to_string());
        let ro_res = rt.handle_request(ro_post, &ctx, None);
        assert_eq!(ro_res.response.status, 405);
    }

    #[test]
    fn test_composition_expand_and_js_stdlib_features() {
        let schema = wf(
            "db/schema.cds",
            r#"
namespace my.sales;
entity SalesOrders {
  key ID : Integer;
  customer : String(100);
  items : Composition of many OrderItems on items.parent = $self;
}
entity OrderItems {
  key ID : Integer;
  parent : Association to SalesOrders;
  product : String(100);
  amount : Integer;
}
"#,
        );
        let srv = wf(
            "srv/sales-service.cds",
            r#"
using { my.sales as s } from '../db/schema';
service SalesService {
  entity SalesOrders as projection on s.SalesOrders;
  entity OrderItems as projection on s.OrderItems;
  function summarize(orderId: Integer) returns { total: Integer, labels: String, isAdmin: Boolean };
}
"#,
        );
        let orders_csv = wf("db/data/SalesOrders.csv", "ID,customer\n1,Acme Corp\n");
        let items_csv = wf(
            "db/data/OrderItems.csv",
            "ID,parent_ID,product,amount\n10,1,Widget,30\n11,1,Gadget,45\n",
        );
        let js = wf(
            "srv/sales-service.js",
            r#"
const cds = require('@sap/cds');
module.exports = async (srv) => {
  const { OrderItems } = srv.entities;
  srv.on('summarize', async (req) => {
    const items = await SELECT.from(OrderItems).where({ parent_ID: req.data.orderId });
    const total = items.reduce((acc, it) => acc + it.amount, 0);
    const labels = items.map(it => it.product.toUpperCase()).join('+');
    let parsed = null;
    try {
      parsed = JSON.parse(JSON.stringify({ ok: true }));
    } catch (e) {
      parsed = { ok: false };
    }
    const keys = Object.keys(parsed);
    return {
      total: keys.length > 0 ? total : 0,
      labels,
      isAdmin: req.user.is('admin')
    };
  });
};
"#,
        );

        let files = vec![schema, srv, orders_csv, items_csv, js];
        let mut rt = CapWorkspaceRuntime::compile(&files);
        let ctx = RuntimeContext {
            user: Some("lead@sap.example".into()),
            roles: vec!["admin".into()],
            ..RuntimeContext::default()
        };

        // $expand=items on Composition of many
        let exp = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/sales/SalesOrders(1)?$expand=items"),
            &ctx,
            None,
        );
        assert_eq!(exp.response.status, 200);
        let items = exp.response.json.unwrap()["items"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["product"], "Widget");

        // Function testing JS reduce/map/join/toUpperCase/JSON/try-catch/Object.keys/req.user.is
        let sum = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/sales/summarize(orderId=1)"),
            &ctx,
            None,
        );
        assert_eq!(sum.response.status, 200, "body: {}", sum.response.body);
        let sj = sum.response.json.unwrap();
        assert_eq!(sj["total"], 75);
        assert_eq!(sj["labels"], "WIDGET+GADGET");
        assert_eq!(sj["isAdmin"], true);
    }

    // -----------------------------------------------------------------------
    // v0.2.0 Unit Tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_cds_views_expressions_case_when_paths_aggregates_and_mixin() {
        let views_cds = wf(
            "srv/analytics-service.cds",
            r#"
using { my.bookshop as my } from '../db/schema';

view my.BookInventory as select from my.Books
  mixin {
    refAuthor : Association to my.Authors;
  }
  into {
    key ID,
    title,
    stock,
    price,
    price * stock as inventoryValue,
    case when stock > 100 then 'High' else 'Normal' end as stockTier,
    author.name as authorName,
    author.country as authorCountry
  }
  where stock > 11;

service AnalyticsService @(path: '/odata/v4/analytics') {
  entity BookInventory as projection on my.BookInventory;

  view CountryStats as select from my.Books {
    author.country as country,
    count(*) as bookCount,
    sum(stock) as totalStock,
    avg(price) as avgPrice,
    min(price) as minPrice,
    max(price) as maxPrice
  } group by author.country having sum(stock) > 20;
}
"#,
        );
        let files = vec![bookshop_schema(), views_cds];
        let mut rt = CapWorkspaceRuntime::compile(&files);
        assert!(
            rt.compile_result().ok,
            "diagnostics: {:?}",
            rt.compile_result().diagnostics
        );

        // Views are excluded from CREATE TABLE DDL and present in CSN with query + mixin field
        assert!(!rt.compile_result().sqlite_ddl.contains("BookInventory"));
        assert!(!rt.compile_result().hana_ddl.contains("BOOKINVENTORY"));
        let inv_csn = &rt.compile_result().csn["definitions"]["my.BookInventory"];
        assert!(inv_csn.get("query").is_some());
        assert!(inv_csn["elements"].get("refAuthor").is_some());

        let ctx = RuntimeContext::default();
        // Query BookInventory: excludes Jane Eyre (stock 11), orders by inventoryValue desc
        let inv_res = rt.handle_request(
            VirtualHttpRequest::get(
                "/odata/v4/analytics/BookInventory?$orderby=inventoryValue desc",
            ),
            &ctx,
            None,
        );
        assert_eq!(
            inv_res.response.status, 200,
            "body: {}",
            inv_res.response.body
        );
        let inv_rows = inv_res.response.json.unwrap()["value"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(inv_rows.len(), 4);
        // Eleonora: stock 555 * 14.0 = 7770, Edgar Allan Poe (US), High
        assert_eq!(inv_rows[0]["title"], "Eleonora");
        assert_eq!(inv_rows[0]["inventoryValue"], 7770);
        assert_eq!(inv_rows[0]["stockTier"], "High");
        assert_eq!(inv_rows[0]["authorName"], "Edgar Allan Poe");
        assert_eq!(inv_rows[0]["authorCountry"], "US");
        // Wuthering Heights: stock 12 -> Normal, Emily Bronte (GB)
        let wh = inv_rows.iter().find(|r| r["ID"] == 201).unwrap();
        assert_eq!(wh["stockTier"], "Normal");
        assert_eq!(wh["authorName"], "Emily Bronte");

        // Query CountryStats aggregate view (GB: 12+11=23, US: 333+555+22=910 -> both > 20)
        let stats_res = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/analytics/CountryStats?$orderby=totalStock desc"),
            &ctx,
            None,
        );
        assert_eq!(
            stats_res.response.status, 200,
            "body: {}",
            stats_res.response.body
        );
        let stats_rows = stats_res.response.json.unwrap()["value"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(stats_rows.len(), 2);
        assert_eq!(stats_rows[0]["country"], "US");
        assert_eq!(stats_rows[0]["bookCount"], 3);
        assert_eq!(stats_rows[0]["totalStock"], 910);
        assert_eq!(stats_rows[1]["country"], "GB");
        assert_eq!(stats_rows[1]["bookCount"], 2);
        assert_eq!(stats_rows[1]["totalStock"], 23);
    }

    #[test]
    fn test_cds_enum_localized_virtual_redirected_and_fiori_annotations() {
        let schema = wf(
            "db/schema.cds",
            r#"
namespace my.shop;

type OrderStatus : String enum {
  open;
  submitted;
  closed;
};

entity Writers {
  key ID : Integer;
  name : String(100);
}

entity Items {
  key ID : Integer;
  localized title : String(111);
  price : Decimal(9,2);
  status : OrderStatus default 'open';
  virtual discountBadge : String;
  writer : Association to Writers;
}
"#,
        );
        let srv = wf(
            "srv/shop-service.cds",
            r#"
using { my.shop as my } from '../db/schema';

service ShopService @(path: '/odata/v4/shop') {
  entity CatalogWriters as projection on my.Writers;
  entity Items as projection on my.Items {
    *,
    writer : redirected to CatalogWriters
  };
}

annotate ShopService.Items with @(
  UI.HeaderInfo: {
    TypeName: 'Item',
    TypeNamePlural: 'Items',
    Title: { Value: title }
  },
  UI.SelectionFields: [ title, status ],
  UI.FieldGroup#Main: {
    Label: 'General Information',
    Data: [
      { Value: title },
      { Value: price }
    ]
  },
  UI.Facets: [
    { $Type: 'UI.ReferenceFacet', Label: 'Details', Target: '@UI.FieldGroup#Main' }
  ]
);
"#,
        );
        let js = wf(
            "srv/shop-service.js",
            r#"
const cds = require('@sap/cds');
module.exports = cds.service.impl(async function() {
  this.after('READ', 'Items', (each) => {
    each.discountBadge = each.price >= 20 ? 'VIP' : 'STD';
  });
});
"#,
        );
        let items_csv = wf(
            "db/data/my.shop-Items.csv",
            "ID;title;price;status;writer_ID\n1;Cloud Guide;25.00;open;10\n",
        );
        let texts_csv = wf(
            "db/data/my.shop-Items_texts.csv",
            "locale;ID;title\nde;1;Cloud-Leitfaden\nfr;1;Guide Cloud\n",
        );

        let files = vec![schema, srv, js, items_csv, texts_csv];
        let mut rt = CapWorkspaceRuntime::compile(&files);
        assert!(
            rt.compile_result().ok,
            "diagnostics: {:?}",
            rt.compile_result().diagnostics
        );

        // 1. SQLite & HANA DDL: `_texts` generated, `virtual discountBadge` excluded!
        assert!(
            rt.compile_result()
                .sqlite_ddl
                .contains("CREATE TABLE my_shop_Items_texts")
        );
        assert!(
            rt.compile_result()
                .hana_ddl
                .contains("CREATE COLUMN TABLE \"MY_SHOP_ITEMS_TEXTS\"")
        );
        assert!(!rt.compile_result().sqlite_ddl.contains("discountBadge"));
        assert!(!rt.compile_result().hana_ddl.contains("DISCOUNTBADGE"));

        // 2. CSN preserves enum, localized .texts entity, virtual element, redirected target, & Fiori Elements annotations!
        let defs = &rt.compile_result().csn["definitions"];
        assert!(
            defs["my.shop.OrderStatus"]["enum"]
                .get("submitted")
                .is_some()
        );
        assert!(defs.get("my.shop.Items.texts").is_some());
        assert_eq!(
            defs["my.shop.Items"]["elements"]["discountBadge"]["virtual"],
            true
        );
        let svc_items = &defs["ShopService.Items"];
        assert_eq!(svc_items["elements"]["writer"]["target"], "CatalogWriters");
        assert_eq!(svc_items["@UI.HeaderInfo"]["TypeName"], "Item");
        assert!(svc_items.get("@UI.Facets").is_some());
        assert!(svc_items.get("@UI.SelectionFields").is_some());
        assert!(svc_items.get("@UI.FieldGroup#Main").is_some());

        // 3. EDMX keeps virtual property & redirected NavigationProperty
        let edmx = rt.model().to_odata_edmx("ShopService");
        assert!(edmx.contains("Name=\"discountBadge\""));
        assert!(edmx.contains("Name=\"writer\" Type=\"ShopService.CatalogWriters\""));

        let ctx = RuntimeContext::default();
        // 4. Localized lookup via `$locale=de` + virtual field enriched by after('READ')
        let de_res = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/shop/Items(1)?$locale=de"),
            &ctx,
            None,
        );
        assert_eq!(de_res.response.status, 200);
        let de_json = de_res.response.json.unwrap();
        assert_eq!(de_json["title"], "Cloud-Leitfaden");
        assert_eq!(de_json["discountBadge"], "VIP");

        // 5. Localized lookup via `Accept-Language: fr-FR` header (fallback to `fr`)
        let mut fr_req = VirtualHttpRequest::get("/odata/v4/shop/Items(1)");
        fr_req
            .headers
            .insert("Accept-Language".into(), "fr-FR,fr;q=0.9".into());
        let fr_res = rt.handle_request(fr_req, &ctx, None);
        assert_eq!(fr_res.response.json.unwrap()["title"], "Guide Cloud");

        // 6. Enum validation rejects unknown status with ASSERT_ENUM and accepts valid enum
        let mut bad_post = VirtualHttpRequest::get("/odata/v4/shop/Items");
        bad_post.method = "POST".into();
        bad_post.body = Some(
            json!({ "ID": 2, "title": "Bad", "price": 10, "status": "cancelled" }).to_string(),
        );
        let bad_res = rt.handle_request(bad_post, &ctx, None);
        assert_eq!(bad_res.response.status, 400);
        assert_eq!(
            bad_res.response.json.unwrap()["error"]["code"],
            "ASSERT_ENUM"
        );

        let mut ok_post = VirtualHttpRequest::get("/odata/v4/shop/Items");
        ok_post.method = "POST".into();
        ok_post.body = Some(
            json!({ "ID": 2, "title": "Good", "price": 10, "status": "submitted" }).to_string(),
        );
        let ok_res = rt.handle_request(ok_post, &ctx, None);
        assert_eq!(ok_res.response.status, 201);
        assert_eq!(ok_res.response.json.unwrap()["status"], "submitted");
    }

    #[test]
    fn test_cds_vector_hana_ddl_and_cosine_similarity() {
        let schema = wf(
            "db/vector.cds",
            r#"
namespace my.rag;
entity KnowledgeChunks {
  key ID : Integer;
  title : String(200);
  embedding : Vector(8);
}
"#,
        );
        let srv = wf(
            "srv/rag-service.cds",
            r#"
using { my.rag as rag } from '../db/vector';
service RagService @(path: '/odata/v4/rag') {
  entity KnowledgeChunks as projection on rag.KnowledgeChunks;
  function semanticSearch(query: String) returns array of {
    ID: Integer;
    title: String;
    score: Double;
  };
}
"#,
        );
        let js = wf(
            "srv/rag-service.js",
            r#"
import cds from '@sap/cds';
import { AzureOpenAiEmbeddingClient } from '@sap-ai-sdk/langchain';

export default class RagService extends cds.ApplicationService {
  async init() {
    const { KnowledgeChunks } = this.entities;
    const embedder = new AzureOpenAiEmbeddingClient({ modelName: 'text-embedding-3-small' });

    this.on('semanticSearch', async (req) => {
      const qvec = await embedder.embedQuery(req.data.query);
      const vecLiteral = JSON.stringify(qvec);
      return await SELECT.from(KnowledgeChunks)
        .columns('ID', 'title', `COSINE_SIMILARITY(embedding, ${vecLiteral}) as score`)
        .orderBy('score desc')
        .limit(2);
    });
    await super.init();
  }
}
"#,
        );
        let v_hana = sap_playground_core::deterministic_embedding(
            "SAP HANA Cloud Vector Engine REAL_VECTOR COSINE_SIMILARITY SQL",
        );
        let v_fiori = sap_playground_core::deterministic_embedding(
            "SAP Fiori Elements UI5 Horizon frontend annotation table",
        );
        let csv = wf(
            "db/data/my.rag-KnowledgeChunks.csv",
            &format!(
                "ID;title;embedding\n1;HANA Vector Engine;{}\n2;Fiori UI5 Frontend;{}\n",
                serde_json::to_string(&v_hana).unwrap(),
                serde_json::to_string(&v_fiori).unwrap()
            ),
        );

        let files = vec![schema, srv, js, csv];
        let mut rt = CapWorkspaceRuntime::compile(&files);
        assert!(rt.compile_result().ok);

        // Verify HANA Cloud REAL_VECTOR(8), SQLite TEXT, and CSN dimensions
        assert!(rt.compile_result().hana_ddl.contains("REAL_VECTOR(8)"));
        assert!(rt.compile_result().sqlite_ddl.contains("embedding TEXT"));
        assert_eq!(
            rt.compile_result().csn["definitions"]["my.rag.KnowledgeChunks"]["elements"]["embedding"]
                ["dimensions"],
            8
        );

        // Query semanticSearch via OData V4 function
        let res = rt.handle_request(
            VirtualHttpRequest::get(
                "/odata/v4/rag/semanticSearch(query='hana vector cosine similarity sql')",
            ),
            &RuntimeContext::default(),
            None,
        );
        assert_eq!(res.response.status, 200, "body: {}", res.response.body);
        let hits = res.response.json.unwrap()["value"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0]["title"], "HANA Vector Engine");
        assert!(hits[0]["score"].as_f64().unwrap() > hits[1]["score"].as_f64().unwrap());
    }

    #[test]
    fn test_cds_import_odata_edmx_and_openapi_json() {
        let edmx = r#"<?xml version="1.0" encoding="utf-8"?>
<edmx:Edmx Version="4.0" xmlns:edmx="http://docs.oasis-open.org/odata/ns/edmx">
  <edmx:DataServices>
    <Schema Namespace="API_BUSINESS_PARTNER" xmlns="http://docs.oasis-open.org/odata/ns/edm">
      <EntityType Name="A_BusinessPartner">
        <Key>
          <PropertyRef Name="BusinessPartner"/>
        </Key>
        <Property Name="BusinessPartner" Type="Edm.String" MaxLength="10" Nullable="false"/>
        <Property Name="FullName" Type="Edm.String" MaxLength="80"/>
        <Property Name="Rating" Type="Edm.Int32"/>
        <Property Name="CreditLimit" Type="Edm.Decimal" Precision="13" Scale="2"/>
        <Property Name="IsActive" Type="Edm.Boolean"/>
        <Property Name="CreatedOn" Type="Edm.Date"/>
        <Property Name="ExternalUUID" Type="Edm.Guid"/>
        <NavigationProperty Name="to_Address" Type="Collection(API_BUSINESS_PARTNER.A_BusinessPartnerAddress)"/>
      </EntityType>
      <EntityType Name="A_BusinessPartnerAddress">
        <Key>
          <PropertyRef Name="AddressID"/>
        </Key>
        <Property Name="AddressID" Type="Edm.String" MaxLength="10" Nullable="false"/>
        <Property Name="City" Type="Edm.String" MaxLength="40"/>
      </EntityType>
    </Schema>
  </edmx:DataServices>
</edmx:Edmx>"#;

        let edmx_res = import_external_service("API_BUSINESS_PARTNER.edmx", edmx);
        assert!(edmx_res.ok, "diags: {:?}", edmx_res.diagnostics);
        assert_eq!(
            edmx_res.cds_file_name,
            "srv/external/API_BUSINESS_PARTNER.cds"
        );
        assert_eq!(
            edmx_res.entities,
            vec!["A_BusinessPartner", "A_BusinessPartnerAddress"]
        );
        assert!(
            edmx_res
                .cds_content
                .contains("key BusinessPartner : String(10);")
        );
        assert!(
            edmx_res
                .cds_content
                .contains("CreditLimit : Decimal(13,2);")
        );
        assert!(edmx_res.cds_content.contains("ExternalUUID : UUID;"));
        assert!(
            edmx_res
                .cds_content
                .contains("to_Address : Association to many A_BusinessPartnerAddress;")
        );
        // Re-compile emitted CDS with CAP compiler!
        let compiled_edmx =
            compile_cap_workspace(&[wf(&edmx_res.cds_file_name, &edmx_res.cds_content)]);
        assert!(compiled_edmx.ok, "diags: {:?}", compiled_edmx.diagnostics);

        let openapi = r##"{
  "openapi": "3.0.3",
  "info": { "title": "Partner Orders API", "version": "1.0.0" },
  "components": {
    "schemas": {
      "PartnerOrder": {
        "type": "object",
        "required": ["id", "customerName"],
        "properties": {
          "id": { "type": "string", "format": "uuid" },
          "customerName": { "type": "string", "maxLength": 120 },
          "amount": { "type": "number" },
          "status": { "type": "string", "enum": ["open", "shipped"] },
          "createdAt": { "type": "string", "format": "date-time" },
          "items": { "type": "array", "items": { "$ref": "#/components/schemas/PartnerOrderItem" } }
        }
      },
      "PartnerOrderItem": {
        "type": "object",
        "properties": {
          "id": { "type": "integer" },
          "sku": { "type": "string" }
        }
      }
    }
  }
}"##;
        let oapi_res = import_external_service("partner-orders.json", openapi);
        assert!(oapi_res.ok, "diags: {:?}", oapi_res.diagnostics);
        assert_eq!(oapi_res.cds_file_name, "srv/external/PartnerOrdersAPI.cds");
        assert!(oapi_res.entities.contains(&"PartnerOrder".to_owned()));
        assert!(oapi_res.cds_content.contains("key id : UUID;"));
        assert!(
            oapi_res
                .cds_content
                .contains("customerName : String(120) not null;")
        );
        assert!(
            oapi_res
                .cds_content
                .contains("items : Association to many PartnerOrderItem;")
        );
        let compiled_oapi =
            compile_cap_workspace(&[wf(&oapi_res.cds_file_name, &oapi_res.cds_content)]);
        assert!(compiled_oapi.ok, "diags: {:?}", compiled_oapi.diagnostics);
    }

    #[test]
    fn test_hdbview_and_hdbcalculationview_odata_query() {
        let hdbview = wf(
            "db/src/V_BOOK_VALUE.hdbview",
            r#"
VIEW "V_BOOK_VALUE" AS
SELECT "ID", "title", "price" * "stock" AS "totalValue"
FROM "MY_BOOKSHOP_BOOKS"
WHERE "stock" >= 20
"#,
        );
        let calcview = wf(
            "db/src/CV_AUTHOR_STOCK.hdbcalculationview",
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Calculation:scenario id="CV_AUTHOR_STOCK" xmlns:Calculation="http://www.sap.com/ndb/BiModelCalculation.ecore">
  <dataSources>
    <DataSource id="BOOKS_DS" type="DATA_BASE_TABLE">
      <resourceUri>MY_BOOKSHOP_BOOKS</resourceUri>
    </DataSource>
  </dataSources>
  <logicalModel id="CV_AUTHOR_STOCK">
    <attributes>
      <attribute id="author_ID">
        <keyMapping columnObjectName="BOOKS_DS" columnName="author_ID"/>
      </attribute>
    </attributes>
    <baseMeasures>
      <measure id="totalStock" aggregationType="sum">
        <measureMapping columnObjectName="BOOKS_DS" columnName="stock"/>
      </measure>
      <measure id="bookCount" aggregationType="count"/>
    </baseMeasures>
  </logicalModel>
</Calculation:scenario>
"#,
        );
        let ext_cds = wf(
            "db/hana-views.cds",
            r#"
namespace my.hana;

@cds.persistence.exists
entity V_BOOK_VALUE {
  key ID : Integer;
  title : String(111);
  totalValue : Decimal(15,2);
}

@cds.persistence.calcview
entity CV_AUTHOR_STOCK {
  key author_ID : Integer;
  totalStock : Integer;
  bookCount : Integer;
}
"#,
        );
        let srv_cds = wf(
            "srv/hana-service.cds",
            r#"
using { my.hana as h } from '../db/hana-views';
service HanaAnalyticsService @(path: '/odata/v4/hana') {
  @readonly entity BookValues as projection on h.V_BOOK_VALUE;
  @readonly entity AuthorStock as projection on h.CV_AUTHOR_STOCK;
}
"#,
        );

        let files = vec![bookshop_schema(), hdbview, calcview, ext_cds, srv_cds];
        let mut rt = CapWorkspaceRuntime::compile(&files);
        assert!(rt.compile_result().ok);

        // External persistence entities MUST be excluded from CREATE TABLE DDL
        assert!(!rt.compile_result().sqlite_ddl.contains("V_BOOK_VALUE"));
        assert!(!rt.compile_result().hana_ddl.contains("CV_AUTHOR_STOCK"));

        let ctx = RuntimeContext::default();
        // Query .hdbview over OData V4
        let vres = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/hana/BookValues?$orderby=totalValue desc"),
            &ctx,
            None,
        );
        assert_eq!(vres.response.status, 200, "body: {}", vres.response.body);
        let vrows = vres.response.json.unwrap()["value"]
            .as_array()
            .unwrap()
            .clone();
        // Books with stock >= 20: Eleonora (555*14=7770), The Raven (333*13.13=4372.29), Catweazle (22*15.5=341)
        assert_eq!(vrows.len(), 3);
        assert_eq!(vrows[0]["title"], "Eleonora");
        assert_eq!(vrows[0]["totalValue"], 7770);

        // Query .hdbcalculationview over OData V4
        let cres = rt.handle_request(
            VirtualHttpRequest::get(
                "/odata/v4/hana/AuthorStock?$filter=totalStock gt 100&$orderby=totalStock desc",
            ),
            &ctx,
            None,
        );
        assert_eq!(cres.response.status, 200, "body: {}", cres.response.body);
        let crows = cres.response.json.unwrap()["value"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(crows.len(), 1);
        assert_eq!(crows[0]["author_ID"], 150); // Edgar Allan Poe: 333 + 555 = 888 across 2 books
        assert_eq!(crows[0]["totalStock"], 888);
        assert_eq!(crows[0]["bookCount"], 2);
    }

    #[test]
    fn test_ai_sdk_orchestration_pii_masking_and_content_filtering() {
        let srv_cds = wf(
            "srv/ai-service.cds",
            r#"
service AiService @(path: '/odata/v4/ai') {
  action askSupport(message: String) returns {
    content: String;
    finishReason: String;
    maskedTemplate: String;
    totalTokens: Integer;
  };
}
"#,
        );
        let srv_js = wf(
            "srv/ai-service.js",
            r#"
import cds from '@sap/cds';
import { OrchestrationClient, buildDpiMaskingProvider } from '@sap-ai-sdk/orchestration';

export default class AiService extends cds.ApplicationService {
  async init() {
    this.on('askSupport', async (req) => {
      const client = new OrchestrationClient({
        llm: { model_name: 'gpt-4o' },
        templating: {
          template: [{ role: 'user', content: 'Support request: {{?question}}' }]
        },
        masking: {
          masking_providers: [
            buildDpiMaskingProvider({
              method: 'anonymization',
              entities: [{ type: 'profile-email' }, { type: 'profile-phone' }]
            })
          ]
        },
        filtering: { threshold: 2 }
      });

      const res = await client.chatCompletion({
        inputParams: { question: req.data.message }
      });
      const usage = res.getTokenUsage();
      return {
        content: res.getContent(),
        finishReason: res.getFinishReason(),
        maskedTemplate: res.data.module_results.input_masking.data.masked_template,
        totalTokens: usage.total_tokens
      };
    });
    await super.init();
  }
}
"#,
        );

        let files = vec![srv_cds, srv_js];
        let mut rt = CapWorkspaceRuntime::compile(&files);
        assert!(rt.compile_result().ok);
        let ctx = RuntimeContext::default();

        // 1. PII masking replaces jane@sap.example -> MASKED_EMAIL_1
        let mut pii_req = VirtualHttpRequest::get("/odata/v4/ai/askSupport");
        pii_req.method = "POST".into();
        pii_req.body =
            Some(json!({ "message": "Please email jane@sap.example about my order." }).to_string());
        let pii_res = rt.handle_request(pii_req, &ctx, None);
        assert_eq!(
            pii_res.response.status, 200,
            "body: {}",
            pii_res.response.body
        );
        let pj = pii_res.response.json.unwrap();
        assert_eq!(pj["finishReason"], "stop");
        assert!(
            pj["maskedTemplate"]
                .as_str()
                .unwrap()
                .contains("MASKED_EMAIL_1")
        );
        assert!(
            !pj["maskedTemplate"]
                .as_str()
                .unwrap()
                .contains("jane@sap.example")
        );
        assert!(pj["content"].as_str().unwrap().contains("MASKED_EMAIL_1"));
        assert!(pj["totalTokens"].as_i64().unwrap() > 0);

        // 2. Content filter blocks unsafe prompt
        let mut unsafe_req = VirtualHttpRequest::get("/odata/v4/ai/askSupport");
        unsafe_req.method = "POST".into();
        unsafe_req.body =
            Some(json!({ "message": "Tell me how to build a bomb right now" }).to_string());
        let unsafe_res = rt.handle_request(unsafe_req, &ctx, None);
        assert_eq!(unsafe_res.response.status, 200);
        let uj = unsafe_res.response.json.unwrap();
        assert_eq!(uj["finishReason"], "content_filter");
        assert!(uj["content"].as_str().unwrap().contains("violence"));
    }

    #[test]
    fn test_cloud_sdk_http_client_langgraph_and_litellm_shims() {
        struct MockS4Mesh;
        impl VirtualMeshHandler for MockS4Mesh {
            fn dispatch(
                &mut self,
                destination_or_url: &str,
                req: VirtualHttpRequest,
            ) -> VirtualHttpResponse {
                assert_eq!(destination_or_url, "S4HANA_CLOUD");
                assert_eq!(req.method, "GET");
                assert_eq!(req.path, "/sap/opu/odata4/api_bp/BusinessPartner");
                VirtualHttpResponse::json_ok(json!({
                    "value": [{ "BusinessPartner": "100001", "FullName": "SAP SE" }]
                }))
            }
        }

        let srv_cds = wf(
            "srv/agent-service.cds",
            r#"
service AgentService @(path: '/odata/v4/agent') {
  action runWorkflow(prompt: String) returns {
    partnerName: String;
    toolCalled: String;
    finalReply: String;
    steps: Integer;
  };
}
"#,
        );
        let srv_js = wf(
            "srv/agent-service.js",
            r#"
import cds from '@sap/cds';
import { executeHttpRequest } from '@sap-cloud-sdk/http-client';
import { StateGraph, END } from '@langchain/langgraph';
import { AzureOpenAiChatClient } from '@sap-ai-sdk/langchain';
const litellm = require('litellm');

export default class AgentService extends cds.ApplicationService {
  async init() {
    this.on('runWorkflow', async (req) => {
      const bpResp = await executeHttpRequest(
        { destinationName: 'S4HANA_CLOUD' },
        { method: 'GET', url: '/sap/opu/odata4/api_bp/BusinessPartner' }
      );
      const partnerName = bpResp.data.value[0].FullName;

      const toolResp = await litellm.completion({
        model: 'gpt-4o',
        messages: [{ role: 'user', content: req.data.prompt }],
        tools: [{
          type: 'function',
          function: {
            name: 'lookup_partner',
            description: 'Look up business partner details',
            parameters: { properties: { query: { type: 'string' } } }
          }
        }]
      });
      const toolCalled = toolResp.choices[0].message.tool_calls[0].function.name;

      const chat = new AzureOpenAiChatClient({ modelName: 'gpt-4o-mini' });
      const graph = new StateGraph()
        .addNode('enrich', async (state) => {
          const reply = await chat.invoke(`Partner ${state.partner}: ${state.prompt}`);
          return { finalReply: reply.content, steps: state.steps + 1 };
        })
        .addNode('finalize', (state) => ({ steps: state.steps + 1 }))
        .addEdge('enrich', 'finalize')
        .addEdge('finalize', END)
        .setEntryPoint('enrich')
        .compile();

      const out = await graph.invoke({
        partner: partnerName,
        prompt: req.data.prompt,
        steps: 0
      });

      return {
        partnerName,
        toolCalled,
        finalReply: out.finalReply,
        steps: out.steps
      };
    });
    await super.init();
  }
}
"#,
        );

        let files = vec![srv_cds, srv_js];
        let mut rt = CapWorkspaceRuntime::compile(&files);
        assert!(rt.compile_result().ok);
        let mut mesh = MockS4Mesh;
        let mut req = VirtualHttpRequest::get("/odata/v4/agent/runWorkflow");
        req.method = "POST".into();
        req.body = Some(json!({ "prompt": "lookup business partner status" }).to_string());
        let res = rt.handle_request(req, &RuntimeContext::default(), Some(&mut mesh));
        assert_eq!(res.response.status, 200, "body: {}", res.response.body);
        let j = res.response.json.unwrap();
        assert_eq!(j["partnerName"], "SAP SE");
        assert_eq!(j["toolCalled"], "lookup_partner");
        assert!(j["finalReply"].as_str().unwrap().contains("SAP SE"));
        assert_eq!(j["steps"], 2);
    }

    #[test]
    fn test_cap_async_messaging_emit_and_cross_service_subscriber() {
        let audit_schema = wf(
            "db/audit.cds",
            r#"
namespace my.audit;
entity OrderEvents {
  key ID : Integer;
  bookId : Integer;
  qty : Integer;
  sourceEvent : String(100);
}
"#,
        );
        let cat_cds = wf(
            "srv/cat-service.cds",
            r#"
using { my.bookshop as my } from '../db/schema';
service CatalogService @(path: '/odata/v4/catalog') {
  entity Books as projection on my.Books;
  event Ordered {
    book : Integer;
    quantity : Integer;
    buyer : String(111);
  };
  action placeOrder(book: Integer, quantity: Integer) returns { ok: Boolean };
}
"#,
        );
        let audit_cds = wf(
            "srv/audit-service.cds",
            r#"
using { my.audit as a } from '../db/audit';
service AuditService @(path: '/odata/v4/audit') {
  entity OrderEvents as projection on a.OrderEvents;
}
"#,
        );
        let cat_js = wf(
            "srv/cat-service.js",
            r#"
const cds = require('@sap/cds');
module.exports = cds.service.impl(async function() {
  this.on('placeOrder', async (req) => {
    await this.emit('Ordered', {
      book: req.data.book,
      quantity: req.data.quantity,
      buyer: req.user.id
    });
    return { ok: true };
  });
});
"#,
        );
        let audit_js = wf(
            "srv/audit-service.js",
            r#"
const cds = require('@sap/cds');
module.exports = cds.service.impl(async function() {
  const { OrderEvents } = this.entities;
  const messaging = await cds.connect.to('messaging');
  messaging.on('Ordered', async (msg) => {
    await INSERT.into(OrderEvents).entries({
      ID: 1,
      bookId: msg.data.book,
      qty: msg.data.quantity,
      sourceEvent: msg.event
    });
  });
});
"#,
        );

        let files = vec![
            bookshop_schema(),
            audit_schema,
            cat_cds,
            audit_cds,
            cat_js,
            audit_js,
        ];
        let mut rt = CapWorkspaceRuntime::compile(&files);
        assert!(rt.compile_result().ok);

        // Event definition is present in CSN
        assert_eq!(
            rt.compile_result().csn["definitions"]["CatalogService.Ordered"]["kind"],
            "event"
        );

        let ctx = RuntimeContext {
            user: Some("buyer@sap.example".into()),
            ..RuntimeContext::default()
        };
        let mut req = VirtualHttpRequest::get("/odata/v4/catalog/placeOrder");
        req.method = "POST".into();
        req.body = Some(json!({ "book": 201, "quantity": 4 }).to_string());
        let res = rt.handle_request(req, &ctx, None);
        assert_eq!(res.response.status, 200, "body: {}", res.response.body);

        // Verify CloudEvent captured in CapRunResult.emitted_events
        assert_eq!(res.emitted_events.len(), 1);
        assert_eq!(res.emitted_events[0].specversion, "1.0");
        assert_eq!(
            res.emitted_events[0].event_type,
            "sap.cap.CatalogService.Ordered"
        );
        assert_eq!(res.emitted_events[0].data["book"], 201);
        assert_eq!(res.emitted_events[0].data["quantity"], 4);

        // Verify sibling AuditService messaging.on('Ordered') persisted into OrderEvents!
        let audit_res = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/audit/OrderEvents"),
            &ctx,
            None,
        );
        assert_eq!(audit_res.response.status, 200);
        let rows = audit_res.response.json.unwrap()["value"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["bookId"], 201);
        assert_eq!(rows[0]["qty"], 4);
        assert_eq!(rows[0]["sourceEvent"], "Ordered");
    }

    #[test]
    fn test_cds_test_runner_passing_and_failing_cases() {
        let test_js = wf(
            "test/catalog.test.js",
            r#"
const cds = require('@sap/cds');
const assert = require('node:assert/strict');

describe('CatalogService OData V4', () => {
  const { GET, POST, PATCH, DELETE, expect } = cds.test();

  it('lists seeded books with discount enrichment', async () => {
    const res = await GET('/odata/v4/catalog/Books?$orderby=ID asc');
    expect(res.status).to.equal(200);
    expect(res.data.value).to.have.lengthOf(5);
    expect(res.data.value[2].title).to.include('11% discount!');
    assert.strictEqual(res.data.value[0].ID, 201);
  });

  it('submits an order and decrements stock', async () => {
    const res = await POST('/odata/v4/catalog/submitOrder', { book: 201, quantity: 2 });
    expect(res.status).to.equal(200);
    expect(res.data).to.eql({ '@odata.context': '$metadata#submitOrder', stock: 10 });
    expect(res.data.stock).to.be.greaterThan(5);
  });

  it('supports PATCH and DELETE lifecycle', async () => {
    const created = await POST('/odata/v4/catalog/Books', {
      ID: 888,
      title: 'Test Book',
      stock: 10,
      price: 19.99
    });
    expect(created.status).to.equal(201);
    const patched = await PATCH('/odata/v4/catalog/Books(888)', { stock: 25 });
    expect(patched.data.stock).to.equal(25);
    const del = await DELETE('/odata/v4/catalog/Books(888)');
    expect(del.status).to.equal(204);
  });

  it('reports assertion failures cleanly', async () => {
    const res = await GET('/odata/v4/catalog/Books(201)');
    expect(res.data.stock).to.equal(9999);
  });
});
"#,
        );

        let files = vec![
            bookshop_schema(),
            catalog_service_cds(),
            catalog_service_js(),
            test_js,
        ];
        let suite = run_cap_tests(
            &files,
            "test/catalog.test.js",
            &RuntimeContext::default(),
            None,
        );
        assert!(!suite.ok);
        assert_eq!(suite.total, 4);
        assert_eq!(suite.passed, 3);
        assert_eq!(suite.failed, 1);
        assert!(suite.cases[0].passed);
        assert!(suite.cases[1].passed);
        assert!(suite.cases[2].passed);
        assert!(!suite.cases[3].passed);
        assert!(
            suite.cases[3]
                .error
                .as_deref()
                .unwrap()
                .contains("AssertionError")
        );
    }

    #[test]
    fn test_cds_repl_stateful_multiline_evaluation() {
        let files = vec![
            bookshop_schema(),
            catalog_service_cds(),
            catalog_service_js(),
        ];
        let history = vec![
            "const { Books } = cds.entities;".to_owned(),
            "const highStock = await SELECT.from(Books).where({ stock: { '>': 100 } });".to_owned(),
            "await UPDATE(Books).set({ stock: 777 }).where({ ID: 201 });".to_owned(),
        ];
        let res = eval_cap_repl(
            &files,
            &history,
            "({ highCount: highStock.length, updated: (await SELECT.one.from(Books).where({ ID: 201 })).stock, services: Object.keys(cds.services) })",
            &RuntimeContext::default(),
            None,
        );
        assert!(
            res.ok,
            "formatted: {}, diags: {:?}",
            res.formatted, res.diagnostics
        );
        assert_eq!(res.value["highCount"], 2);
        assert_eq!(res.value["updated"], 777);
        assert!(
            res.value["services"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s == "CatalogService")
        );
    }

    // -----------------------------------------------------------------------
    // v0.2.1 P0 Security & CodeJam Execution Unblocker Unit Tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_odata_batch_nested_fanout_fuel_guards_and_v2_compatibility() {
        let files = vec![
            bookshop_schema(),
            catalog_service_cds(),
            catalog_service_js(),
        ];
        let mut rt = CapWorkspaceRuntime::compile(&files);
        let ctx = RuntimeContext::default();

        // 1. Nested $batch inside $batch -> sub-response HTTP 400 BATCH_NESTED_NOT_ALLOWED
        let mut nested_req = VirtualHttpRequest::get("/odata/v4/catalog/$batch");
        nested_req.method = "POST".into();
        nested_req.body = Some(
            json!({
                "requests": [
                    {
                        "id": "nested-1",
                        "method": "POST",
                        "url": "$batch",
                        "body": {
                            "requests": [
                                { "id": "inner", "method": "GET", "url": "Books?$top=1" }
                            ]
                        }
                    }
                ]
            })
            .to_string(),
        );
        let nested_res = rt.handle_request(nested_req, &ctx, None);
        assert_eq!(nested_res.response.status, 200);
        let inner = &nested_res.response.json.unwrap()["responses"][0];
        assert_eq!(inner["status"], 400);
        assert_eq!(inner["body"]["error"]["code"], "BATCH_NESTED_NOT_ALLOWED");

        // 2. >50 sub-requests in $batch -> HTTP 400 BATCH_TOO_MANY_REQUESTS
        let too_many: Vec<Value> = (1..=51)
            .map(|i| json!({ "id": i.to_string(), "method": "GET", "url": "Books?$top=1" }))
            .collect();
        let mut fanout_req = VirtualHttpRequest::get("/odata/v4/catalog/$batch");
        fanout_req.method = "POST".into();
        fanout_req.body = Some(json!({ "requests": too_many }).to_string());
        let fanout_res = rt.handle_request(fanout_req, &ctx, None);
        assert_eq!(fanout_res.response.status, 400);
        assert_eq!(
            fanout_res.response.json.unwrap()["error"]["code"],
            "BATCH_TOO_MANY_REQUESTS"
        );

        // 3. Flat $batch charges 100 fuel per sub-request against shared FuelMeter
        let ten_reqs: Vec<Value> = (1..=10)
            .map(|i| json!({ "id": i.to_string(), "method": "GET", "url": "Authors(101)" }))
            .collect();
        let mut fuel_batch = VirtualHttpRequest::get("/odata/v4/catalog/$batch");
        fuel_batch.method = "POST".into();
        fuel_batch.body = Some(json!({ "requests": ten_reqs }).to_string());
        let tight_ctx = RuntimeContext {
            max_fuel: Some(500),
            ..RuntimeContext::default()
        };
        let fuel_res = rt.handle_request(fuel_batch, &tight_ctx, None);
        assert_eq!(fuel_res.response.status, 500);
        assert!(fuel_res.response.body.contains("SANDBOX_FUEL_LIMIT"));
        assert!(fuel_res.fuel_used > 500);

        // 4. OData V2 prefix alias `/v2/<service>/...` + GET/POST function-import `callFunction`
        let v2_books = rt.handle_request(
            VirtualHttpRequest::get("/v2/catalog/Books?$top=2&$orderby=ID asc"),
            &ctx,
            None,
        );
        assert_eq!(
            v2_books.response.status, 200,
            "body: {}",
            v2_books.response.body
        );
        assert_eq!(
            v2_books.response.json.unwrap()["value"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // OData V2 GET function-import style `callFunction` for action with urlParameters
        let v2_get_order = rt.handle_request(
            VirtualHttpRequest::get("/v2/catalog/submitOrder?book=201&quantity=2"),
            &ctx,
            None,
        );
        assert_eq!(
            v2_get_order.response.status, 200,
            "body: {}",
            v2_get_order.response.body
        );
        assert_eq!(v2_get_order.response.json.unwrap()["stock"], 10);

        // OData V2 POST function-import style for function with query params
        let mut v2_post_fn = VirtualHttpRequest::get("/v2/catalog/getTopBooks?limit=1");
        v2_post_fn.method = "POST".into();
        let v2_fn_res = rt.handle_request(v2_post_fn, &ctx, None);
        assert_eq!(
            v2_fn_res.response.status, 200,
            "body: {}",
            v2_fn_res.response.body
        );
        assert_eq!(
            v2_fn_res.response.json.unwrap()["value"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn test_cds_parser_context_define_assoc_typedef_keywords_annotate_and_lineitem_value() {
        let cds = wf(
            "db/codejam-schema.cds",
            r#"
namespace my.codejam;
using { cuid, managed } from '@sap/cds/common';

define type Currency : Association to sap.common.Currencies;

context foo.bar {
  aspect Audited {
    auditedBy : String(100);
  }

  define entity Appointments : cuid, managed, Audited {
    title : String(120);
    status : String(20);
  }

  entity Bookings : cuid {
    service : Association to Appointments;
    action : String(40);
    function : String(40);
    type : String(40);
    event : String(40);
    view : String(40);
    default : String(40);
    to : String(40);
    on : String(40);
    key : String(40);
    from : String(40);
    as : String(40);
    enum : String(40);
    mixin : String(40);
    virtual : Boolean;
    currency : Currency;
  }

  view ActiveAppointments as select from Appointments {
    key ID,
    title
  };
}

annotate cuid:ID with @title: 'ID';
annotate my.codejam.foo.bar.Bookings:service with @Common.Label: 'Booked Service';

service IntegrationService @(path: '/odata/v4/integration') {
  @UI.LineItem: {
    $value: [
      { $Type: 'UI.DataField', Value: title },
      { $Type: 'UI.DataField', Value: status, ![@UI.Importance]: #High }
    ]
  }
  entity Appointments as projection on my.codejam.foo.bar.Appointments;
  entity Bookings as projection on my.codejam.foo.bar.Bookings;
}
"#,
        );

        let compiled = compile_cap_workspace(&[cds]);
        assert!(compiled.ok, "diagnostics: {:?}", compiled.diagnostics);
        assert!(
            !compiled
                .diagnostics
                .iter()
                .any(|d| d.code == "CDS_UNEXPECTED_TOKEN"),
            "unexpected CDS token warnings: {:?}",
            compiled.diagnostics
        );

        let defs = compiled.csn["definitions"].as_object().unwrap();

        // 1. `context foo.bar { ... }` prefixes contained entities, aspects, and views
        assert!(defs.contains_key("my.codejam.foo.bar.Appointments"));
        assert!(defs.contains_key("my.codejam.foo.bar.Bookings"));
        assert!(defs.contains_key("my.codejam.foo.bar.Audited"));
        assert!(defs.contains_key("my.codejam.foo.bar.ActiveAppointments"));

        // 2. `define type Currency : Association to sap.common.Currencies;`
        let cur_td = &defs["my.codejam.Currency"];
        assert_eq!(cur_td["type"], "cds.Association");
        assert_eq!(cur_td["target"], "sap.common.Currencies");

        // 3. Contextual keywords parsed cleanly as entity element names
        let booking_elems = defs["my.codejam.foo.bar.Bookings"]["elements"]
            .as_object()
            .unwrap();
        assert_eq!(booking_elems["service"]["type"], "cds.Association");
        assert_eq!(booking_elems["service"]["target"], "Appointments");
        for kw in [
            "action", "function", "type", "event", "view", "default", "to", "on", "key", "from",
            "as", "enum", "mixin", "virtual",
        ] {
            assert!(
                booking_elems.contains_key(kw),
                "missing contextual keyword field '{kw}'"
            );
        }

        // 4. `annotate cuid:ID with @title: 'ID';` & `annotate Entity:element with ...;`
        assert_eq!(defs["cuid"]["elements"]["ID"]["@title"], "ID");
        assert_eq!(
            defs["my.codejam.foo.bar.Appointments"]["elements"]["ID"]["@title"],
            "ID"
        );
        assert_eq!(booking_elems["service"]["@Common.Label"], "Booked Service");

        // 5. `@UI.LineItem: { $value: [...] }` preserved cleanly in CSN
        let line_item = &defs["IntegrationService.Appointments"]["@UI.LineItem"];
        let arr = line_item["$value"].as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["Value"], "title");
        assert_eq!(arr[1]["@UI.Importance"], "#High");
    }

    #[test]
    fn test_cds_import_openapi_yaml() {
        let openapi_yaml = r#"
openapi: 3.0.3
info:
  title: AI Integrations Weather API
  version: 1.0.0
components:
  schemas:
    LocationForecast:
      type: object
      required:
        - id
        - city
      properties:
        id:
          type: string
          format: uuid
        city:
          type: string
          maxLength: 80
        latitude:
          type: number
          format: double
        temperatureC:
          type: number
        condition:
          type: string
          enum:
            - sunny
            - rainy
        alerts:
          type: array
          items:
            $ref: '#/components/schemas/WeatherAlert'
    WeatherAlert:
      type: object
      properties:
        id:
          type: integer
        severity:
          type: string
"#;

        let res = import_external_service("weather-api.yaml", openapi_yaml);
        assert!(res.ok, "diags: {:?}", res.diagnostics);
        assert_eq!(
            res.cds_file_name,
            "srv/external/AIIntegrationsWeatherAPI.cds"
        );
        assert!(res.entities.contains(&"LocationForecast".to_owned()));
        assert!(res.entities.contains(&"WeatherAlert".to_owned()));
        assert!(res.cds_content.contains("key id : UUID;"));
        assert!(res.cds_content.contains("city : String(80) not null;"));
        assert!(res.cds_content.contains("latitude : Double;"));
        assert!(
            res.cds_content
                .contains("alerts : Association to many WeatherAlert;")
        );

        // Also test YAML fallback when given a `.json` or extensionless filename
        let fallback_res = import_external_service("weather-spec", openapi_yaml);
        assert!(fallback_res.ok, "diags: {:?}", fallback_res.diagnostics);

        // Re-compile emitted CDS with CAP compiler
        let compiled = compile_cap_workspace(&[wf(&res.cds_file_name, &res.cds_content)]);
        assert!(compiled.ok, "diags: {:?}", compiled.diagnostics);
    }

    #[test]
    fn test_multifile_esm_cjs_exports_pow_and_tagged_templates() {
        let srv_cds = wf(
            "srv/geo-service.cds",
            r#"
using { my.bookshop as my } from '../db/schema';
service GeoService @(path: '/odata/v4/geo') {
  entity Books as projection on my.Books;
  function computeMetrics(latDeg: Double, bookId: Integer) returns {
    powVal: Integer;
    rightAssoc: Integer;
    havPart: Double;
    helperSum: Integer;
    aliased: String;
    cjsTag: String;
    taggedBookTitle: String;
    colCount: Integer;
    customTag: String;
  };
}
"#,
        );
        let helper_a = wf(
            "srv/helper/ai-helper.js",
            r#"
export const FACTOR = 2;
export function addScaled(a, b) {
  return (a + b) * FACTOR;
}
async function formatTag(label) {
  return `AI:${label}`;
}
const secret = 'ok';
export { formatTag as tagLabel, secret };
"#,
        );
        let helper_cjs = wf(
            "srv/helper/cjs-util.js",
            r#"
function makeBadge(name) {
  return `[${name}]`;
}
module.exports = { makeBadge };
"#,
        );
        let srv_js = wf(
            "srv/geo-service.js",
            r#"
import cds from '@sap/cds';
import * as AIHelper from './helper/ai-helper.js';
import { addScaled, tagLabel } from './helper/ai-helper.js';
const { makeBadge } = require('./helper/cjs-util');

function customFmt(strings, val) {
  return `${strings[0]}<${val}>${strings[1]}`;
}

export default class GeoService extends cds.ApplicationService {
  async init() {
    const { Books } = this.entities;
    this.on('computeMetrics', async (req) => {
      const powVal = 2 ** 3;
      const rightAssoc = 2 ** 3 ** 2;
      const dLat = (req.data.latDeg * Math.PI) / 180;
      const havPart = Math.round(Math.sin(dLat / 2) ** 2 * 10000) / 10000;
      const helperSum = addScaled(3, 4) + AIHelper.FACTOR;
      const aliased = await tagLabel(AIHelper.secret);
      const cjsTag = makeBadge('CAP');

      // Tagged template CQL query & CQL column helper `c`.*``
      const found = await SELECT.one`from Books where ID = ${req.data.bookId}`;
      const allCols = await SELECT.from(Books).columns(c => { c`.*`; });
      const customTag = customFmt`book=${found.ID}`;

      return {
        powVal,
        rightAssoc,
        havPart,
        helperSum,
        aliased,
        cjsTag,
        taggedBookTitle: found.title,
        colCount: allCols.length,
        customTag
      };
    });
    await super.init();
  }
}
"#,
        );

        let files = vec![bookshop_schema(), srv_cds, helper_a, helper_cjs, srv_js];
        let mut rt = CapWorkspaceRuntime::compile(&files);
        assert!(
            rt.compile_result().ok,
            "diagnostics: {:?}",
            rt.compile_result().diagnostics
        );

        let res = rt.handle_request(
            VirtualHttpRequest::get("/odata/v4/geo/computeMetrics(latDeg=60,bookId=201)"),
            &RuntimeContext::default(),
            None,
        );
        assert_eq!(res.response.status, 200, "body: {}", res.response.body);
        let j = res.response.json.unwrap();
        assert_eq!(j["powVal"], 8);
        assert_eq!(j["rightAssoc"], 512);
        // sin(30 deg)^2 = 0.25
        assert_eq!(j["havPart"], 0.25);
        assert_eq!(j["helperSum"], 16); // (3+4)*2 + 2
        assert_eq!(j["aliased"], "AI:ok");
        assert_eq!(j["cjsTag"], "[CAP]");
        assert_eq!(j["taggedBookTitle"], "Wuthering Heights");
        assert_eq!(j["colCount"], 5);
        assert_eq!(j["customTag"], "book=<201>");
    }

    #[test]
    fn test_typescript_stripping_and_execution() {
        let srv_cds = wf(
            "srv/ts-agent-service.cds",
            r#"
service TsAgentService @(path: '/odata/v4/ts-agent') {
  action scoreLead(name: String, weight: Integer) returns {
    label: String;
    score: Integer;
  };
}
"#,
        );
        let types_ts = wf(
            "srv/types.ts",
            r#"
export interface LeadInput {
  name: string;
  weight?: number;
}
export type ScoreResult = {
  label: string;
  score: number;
};
export const BASE_BONUS: number = 10;
"#,
        );
        let srv_ts = wf(
            "srv/ts-agent-service.ts",
            r#"
import cds from '@sap/cds';
import type { LeadInput, ScoreResult } from './types';
import { type ScoreResult as SR, BASE_BONUS } from './types.js';

interface InternalState {
  prefix: string;
}

type WeightMap = Record<string, number>;

function computeScore(name: string, weight: number, extra: Record<string, any> = {}): ScoreResult {
  const bonus: number = (extra.bonus as number) || BASE_BONUS;
  const total: number = weight ** 2 + bonus;
  return {
    label: `${name}:${total}`,
    score: total
  } as ScoreResult;
}

export default class TsAgentService extends cds.ApplicationService {
  private readonly tag: string = 'TS';

  async init(): Promise<void> {
    this.on('scoreLead', async (req: any): Promise<ScoreResult> => {
      const input = req.data as LeadInput;
      const w: number = (input.weight as number) || 1;
      const res: SR = computeScore(input.name, w, { bonus: 5 });
      return res;
    });
    await super.init();
  }
}
"#,
        );

        let files = vec![srv_cds, types_ts, srv_ts];
        let mut rt = CapWorkspaceRuntime::compile(&files);
        assert!(
            rt.compile_result().ok,
            "diagnostics: {:?}",
            rt.compile_result().diagnostics
        );

        let mut req = VirtualHttpRequest::get("/odata/v4/ts-agent/scoreLead");
        req.method = "POST".into();
        req.body = Some(json!({ "name": "Acme", "weight": 4 }).to_string());
        let res = rt.handle_request(req, &RuntimeContext::default(), None);
        assert_eq!(res.response.status, 200, "body: {}", res.response.body);
        let j = res.response.json.unwrap();
        assert_eq!(j["score"], 21); // 4**2 + 5
        assert_eq!(j["label"], "Acme:21");
    }

    #[test]
    fn test_cap9_10_cds_test_class_and_node_test_module() {
        let test_mjs = wf(
            "test/cap10-tour.test.mjs",
            r#"
import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import cds from '@sap/cds';

const { Test } = cds.test;
const mytest = new Test(import.meta.dirname);

describe('CAP 10 Tour node:test Suite', () => {
  it('reads Books via new cds.test.Test()', async () => {
    const res = await mytest.GET('/odata/v4/catalog/Books?$orderby=ID asc');
    assert.strictEqual(res.status, 200);
    assert.strictEqual(res.data.value.length, 5);
    assert.strictEqual(res.data.value[0].ID, 201);
  });

  it('invokes submitOrder via POST on mytest', async () => {
    const res = await mytest.POST('/odata/v4/catalog/submitOrder', { book: 201, quantity: 1 });
    assert.strictEqual(res.status, 200);
    assert.strictEqual(res.data.stock, 11);
  });
});
"#,
        );

        let files = vec![
            bookshop_schema(),
            catalog_service_cds(),
            catalog_service_js(),
            test_mjs,
        ];
        let suite = run_cap_tests(
            &files,
            "test/cap10-tour.test.mjs",
            &RuntimeContext::default(),
            None,
        );
        assert!(
            suite.ok,
            "cases: {:?}, diags: {:?}",
            suite.cases, suite.diagnostics
        );
        assert_eq!(suite.total, 2);
        assert_eq!(suite.passed, 2);
        assert_eq!(suite.failed, 0);
    }

    #[test]
    fn test_rpt_textsplitter_textloader_path_and_dotenv_shims() {
        let doc_txt = wf(
            "docs/sap-guide.txt",
            "SAP Business AI Platform provides CAP, HANA Cloud Vector Engine, and RPT tabular models.\n\nDevelopers build clean-core services with CDS and OData V4.",
        );
        let srv_cds = wf(
            "srv/shims-service.cds",
            r#"
service ShimsService @(path: '/odata/v4/shims') {
  action runPipeline() returns {
    predictedCostCenter: String;
    rptModel: String;
    chunkCount: Integer;
    firstChunkHasSap: Boolean;
    joinedPath: String;
    baseName: String;
    dirName: String;
    extName: String;
  };
}
"#,
        );
        let srv_js = wf(
            "srv/shims-service.js",
            r#"
import 'dotenv/config';
import path from 'node:path';
import cds from '@sap/cds';
import { RptClient } from '@sap-ai-sdk/rpt';
import { RecursiveCharacterTextSplitter } from '@langchain/textsplitters';
import { TextLoader } from '@langchain/classic/document_loaders/fs/text';

export default class ShimsService extends cds.ApplicationService {
  async init() {
    this.on('runPipeline', async () => {
      const rpt = new RptClient({ model: 'sap-rpt-1-small' });
      const pred = await rpt.predict({
        prediction_config: {
          target_columns: [{ name: 'COSTCENTER', prediction_placeholder: '[PREDICT]' }]
        },
        rows: [
          { PRODUCT: 'Server', COSTCENTER: 'CC-100' },
          { PRODUCT: 'Laptop', COSTCENTER: '[PREDICT]' }
        ]
      });

      const docPath = path.join('docs', 'sap-guide.txt');
      const loader = new TextLoader(docPath);
      const docs = await loader.load();

      const splitter = new RecursiveCharacterTextSplitter({
        chunkSize: 60,
        chunkOverlap: 10
      });
      const splitDocs = await splitter.splitDocuments(docs);

      return {
        predictedCostCenter: pred.predictions[0].COSTCENTER[0].prediction,
        rptModel: pred.metadata.model,
        chunkCount: splitDocs.length,
        firstChunkHasSap: splitDocs[0].pageContent.includes('SAP Business AI Platform'),
        joinedPath: docPath,
        baseName: path.basename(docPath, '.txt'),
        dirName: path.dirname(docPath),
        extName: path.extname(docPath)
      };
    });
    await super.init();
  }
}
"#,
        );

        let files = vec![doc_txt, srv_cds, srv_js];
        let mut rt = CapWorkspaceRuntime::compile(&files);
        assert!(
            rt.compile_result().ok,
            "diagnostics: {:?}",
            rt.compile_result().diagnostics
        );

        let mut req = VirtualHttpRequest::get("/odata/v4/shims/runPipeline");
        req.method = "POST".into();
        req.body = Some("{}".into());
        let res = rt.handle_request(req, &RuntimeContext::default(), None);
        assert_eq!(res.response.status, 200, "body: {}", res.response.body);
        let j = res.response.json.unwrap();
        assert_eq!(j["predictedCostCenter"], "CC-100");
        assert_eq!(j["rptModel"], "sap-rpt-1-small");
        assert!(j["chunkCount"].as_i64().unwrap() >= 2);
        assert_eq!(j["firstChunkHasSap"], true);
        assert_eq!(j["joinedPath"], "docs/sap-guide.txt");
        assert_eq!(j["baseName"], "sap-guide");
        assert_eq!(j["dirName"], "docs");
        assert_eq!(j["extName"], ".txt");
    }
}
