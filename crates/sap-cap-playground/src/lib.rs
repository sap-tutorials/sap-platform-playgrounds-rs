//! Pure-Rust SAP CAP (Cloud Application Programming Model) Node.js Engine for the
//! SAP Business AI Platform WebAssembly Playground.
//!
//! Zero OS/FS/network/C dependencies (`#![forbid(unsafe_code)]`), deterministic fuel-capped
//! JavaScript handler execution, full CDS parser/CSN/SQLite/SAP HANA Cloud DDL/OData V4 EDMX
//! compiler, in-memory CQL database, and OData V4 HTTP + RBAC router.

#![forbid(unsafe_code)]

pub mod cds_parser;
pub mod db;
pub mod js_vm;
pub mod odata;

pub use cds_parser::{
    ActionKind, CdsAction, CdsAspect, CdsEntity, CdsField, CdsModel, CdsParam, CdsReturnType,
    CdsService, CdsTypeDef, lint_cap_workspace, parse_cds_workspace,
};
pub use db::{CapDatabase, CqlSelect, DbError, FilterExpr, OrderBy, TableData, UpdateOp};
pub use js_vm::{JsError, JsProgram, parse_js_handler};
pub use odata::{dispatch_odata_request, parse_odata_filter};

use sap_playground_core::diagnostics::ConsoleBuffer;
use sap_playground_core::{
    ConsoleEntry, DiagnosticSeverity, FuelMeter, PlaygroundDiagnostic, RuntimeContext,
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
    pub fuel_used: u64,
    pub fuel_limit: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csn: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sqlite_ddl: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hana_ddl: Option<String>,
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

        // 3. Parse JS handlers and bind them to services
        let mut parsed_programs = Vec::new();
        for file in files {
            let lower = file.name.to_ascii_lowercase();
            if (lower.ends_with(".js") || lower.ends_with(".mjs")) && !lower.starts_with("test/") {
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
                fuel_used: fuel.used(),
                fuel_limit: fuel.limit(),
                csn: Some(self.compile_result.csn.clone()),
                sqlite_ddl: Some(self.compile_result.sqlite_ddl.clone()),
                hana_ddl: Some(self.compile_result.hana_ddl.clone()),
            };
        }

        let response = dispatch_odata_request(
            &self.compile_result.model,
            &self.js_bindings,
            &mut self.db,
            &req,
            ctx,
            &mut fuel,
            &mut console,
            mesh,
        );

        let ok = response.status < 500;
        CapRunResult {
            ok,
            response,
            diagnostics: self.compile_result.diagnostics.clone(),
            console: console.into_entries(),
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

    for prog in programs {
        let js_stem = strip_ext(&prog.file_name);
        let js_base = prog
            .file_name
            .rsplit('/')
            .next()
            .unwrap_or(&prog.file_name)
            .to_ascii_lowercase();

        if js_base == "server.js" || js_base == "server.mjs" {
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

        if !matched_any && let Some(only_svc) = &single_service {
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
}
