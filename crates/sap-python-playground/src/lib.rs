//! Pure-Rust deterministic Python 3 interpreter and SAP Business AI Platform
//! educational mock shims (`hdbcli`, `hana_ml`, `gen_ai_hub`, `ai_core_sdk`,
//! `cfenv`, `sap.cf_logging`, and Virtual Mesh `requests`) targeting native and
//! `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]

pub mod hana_sql;
pub mod lexer;
pub mod parser;
pub mod sap_shims;
pub mod stdlib;
pub mod value;
pub mod vm;

use crate::parser::parse;
use crate::vm::Vm;
use sap_playground_core::{
    ConsoleEntry, ConsoleLevel, DiagnosticSeverity, PlaygroundDiagnostic, RuntimeContext,
    SeedTable, VirtualMeshHandler, WorkspaceFile, validate_workspace,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PythonRunResult {
    pub ok: bool,
    pub console: Vec<ConsoleEntry>,
    pub diagnostics: Vec<PlaygroundDiagnostic>,
    pub tables: Vec<SeedTable>,
    pub fuel_used: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Statically parses all Python files in a workspace and returns structured diagnostics.
pub fn check_python_workspace(files: &[WorkspaceFile]) -> Vec<PlaygroundDiagnostic> {
    let mut diagnostics = Vec::new();
    if let Err(err) = validate_workspace(files) {
        diagnostics.push(PlaygroundDiagnostic {
            code: "SANDBOX_LIMIT".to_owned(),
            severity: DiagnosticSeverity::Error,
            message: err.to_string(),
            file: files
                .first()
                .map(|f| f.name.clone())
                .unwrap_or_else(|| "main.py".to_owned()),
            line: 1,
            column: 1,
            end_line: None,
            end_column: None,
            quick_fix: None,
        });
        return diagnostics;
    }

    let has_py = files.iter().any(is_python_file);
    for f in files {
        if has_py && !is_python_file(f) {
            continue;
        }
        if let Err(err) = parse(&f.content) {
            diagnostics.push(err.into_diagnostic(&f.name));
        }
    }
    diagnostics
}

/// Parses and executes a Python 3 workspace inside the deterministic, fuel-capped
/// SAP Business AI Platform sandbox VM.
pub fn run_python_workspace(
    files: &[WorkspaceFile],
    entry_file: Option<&str>,
    ctx: &RuntimeContext,
    vcap_services: Option<&serde_json::Value>,
    mesh: Option<&mut dyn VirtualMeshHandler>,
) -> PythonRunResult {
    if let Err(err) = validate_workspace(files) {
        let msg = err.to_string();
        return PythonRunResult {
            ok: false,
            console: vec![ConsoleEntry {
                level: ConsoleLevel::Error,
                text: msg.clone(),
                data: None,
            }],
            diagnostics: vec![PlaygroundDiagnostic {
                code: "SANDBOX_LIMIT".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: msg.clone(),
                file: "main.py".to_owned(),
                line: 1,
                column: 1,
                end_line: None,
                end_column: None,
                quick_fix: None,
            }],
            tables: Vec::new(),
            fuel_used: 0,
            error: Some(msg),
        };
    }

    let Some(entry) = select_entry_file(files, entry_file) else {
        let msg = match entry_file {
            Some(name) => format!("Entry Python file '{name}' not found in workspace"),
            None => "No Python source files found in workspace".to_owned(),
        };
        return PythonRunResult {
            ok: false,
            console: vec![ConsoleEntry {
                level: ConsoleLevel::Error,
                text: msg.clone(),
                data: None,
            }],
            diagnostics: vec![PlaygroundDiagnostic {
                code: "PY_NO_ENTRY".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: msg.clone(),
                file: entry_file.unwrap_or("main.py").to_owned(),
                line: 1,
                column: 1,
                end_line: None,
                end_column: None,
                quick_fix: None,
            }],
            tables: Vec::new(),
            fuel_used: 0,
            error: Some(msg),
        };
    };

    let program = match parse(&entry.content) {
        Ok(p) => p,
        Err(err) => {
            let diag = err.into_diagnostic(&entry.name);
            let msg = format!(
                "SyntaxError in '{}' (line {}, col {}): {}",
                diag.file, diag.line, diag.column, diag.message
            );
            return PythonRunResult {
                ok: false,
                console: vec![ConsoleEntry {
                    level: ConsoleLevel::Error,
                    text: msg.clone(),
                    data: None,
                }],
                diagnostics: vec![diag],
                tables: Vec::new(),
                fuel_used: 0,
                error: Some(msg),
            };
        }
    };

    let mut vm = Vm::new(files, ctx.clone(), vcap_services, mesh);
    match vm.exec_program(&program, "__main__") {
        Ok(_) => {
            let tables = vm.hana.borrow().snapshot_tables();
            let fuel_used = vm.fuel.used();
            PythonRunResult {
                ok: true,
                console: vm.console.into_entries(),
                diagnostics: Vec::new(),
                tables,
                fuel_used,
                error: None,
            }
        }
        Err(exc) => {
            let msg = exc.format_display();
            vm.console.push(ConsoleLevel::Error, msg.clone());
            let diag = PlaygroundDiagnostic {
                code: if exc.is_sandbox_error {
                    "SANDBOX_LIMIT".to_owned()
                } else {
                    format!("PY_{}", exc.exc_type.to_ascii_uppercase())
                },
                severity: DiagnosticSeverity::Error,
                message: msg.clone(),
                file: entry.name.clone(),
                line: exc.line.unwrap_or(1),
                column: exc.col.unwrap_or(1),
                end_line: None,
                end_column: None,
                quick_fix: None,
            };
            let tables = vm.hana.borrow().snapshot_tables();
            let fuel_used = vm.fuel.used();
            PythonRunResult {
                ok: false,
                console: vm.console.into_entries(),
                diagnostics: vec![diag],
                tables,
                fuel_used,
                error: Some(msg),
            }
        }
    }
}

fn is_python_file(file: &WorkspaceFile) -> bool {
    file.name.to_ascii_lowercase().ends_with(".py")
        || file
            .lang
            .as_deref()
            .is_some_and(|l| l.eq_ignore_ascii_case("python") || l.eq_ignore_ascii_case("py"))
}

fn select_entry_file<'a>(
    files: &'a [WorkspaceFile],
    entry_file: Option<&str>,
) -> Option<&'a WorkspaceFile> {
    if let Some(target) = entry_file {
        let norm_target = target.trim_start_matches("./").replace('\\', "/");
        return files.iter().find(|f| {
            let norm = f.name.trim_start_matches("./").replace('\\', "/");
            norm == norm_target
        });
    }
    for preferred in ["main.py", "app.py"] {
        if let Some(f) = files.iter().find(|f| {
            let base = f
                .name
                .replace('\\', "/")
                .rsplit('/')
                .next()
                .unwrap_or(&f.name)
                .to_ascii_lowercase();
            base == preferred
        }) {
            return Some(f);
        }
    }
    files
        .iter()
        .find(|f| is_python_file(f))
        .or_else(|| files.first())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sap_playground_core::{VirtualHttpRequest, VirtualHttpResponse};

    fn py_file(name: &str, content: &str) -> WorkspaceFile {
        WorkspaceFile {
            name: name.to_owned(),
            lang: Some("python".to_owned()),
            content: content.to_owned(),
        }
    }

    fn console_text(res: &PythonRunResult) -> String {
        res.console
            .iter()
            .map(|e| e.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn python_core_language_features() {
        let code = r#"
# Functions, recursion, defaults, *args, **kwargs
def fib(n):
    if n <= 1:
        return n
    return fib(n - 1) + fib(n - 2)

def make_adder(base):
    return lambda x: base + x

add10 = make_adder(10)

# Comprehensions, f-strings, chained comparisons, slicing
nums = [x * 2 for x in range(1, 6) if 1 <= x <= 4]
squares = {k: k ** 2 for k in range(1, 4)}
rev = "SAP_CLOUD"[::-1]

# Classes, inheritance, super()
class Animal:
    def __init__(self, name):
        self.name = name
    def speak(self):
        return f"{self.name} makes sound"

class Dog(Animal):
    def __init__(self, name, breed):
        super().__init__(name)
        self.breed = breed
    def speak(self):
        return f"{self.name} ({self.breed}) barks"

dog = Dog("Rex", "Shepherd")

# Context manager (`with`) and try/except/finally
events = []
class Resource:
    def __enter__(self):
        events.append("enter")
        return "handle"
    def __exit__(self, exc_type, exc_val, tb):
        events.append("exit")
        return False

with Resource() as h:
    events.append(h)

caught = ""
try:
    x = 10 / 0
except ZeroDivisionError as e:
    caught = f"caught:{e}"
finally:
    events.append("finally")

score = 0.91234
print(f"fib6={fib(6)}, add={add10(5)}, nums={nums}, sq={squares[3]}, rev={rev}")
print(f"dog={dog.speak()}, score={score:.2f}, caught={caught}, events={','.join(events)}")
"#;
        let res = run_python_workspace(
            &[py_file("main.py", code)],
            None,
            &RuntimeContext::default(),
            None,
            None,
        );
        assert!(res.ok, "unexpected error: {:?}", res.error);
        let out = console_text(&res);
        assert!(out.contains("fib6=8, add=15, nums=[2, 4, 6, 8], sq=9, rev=DUOLC_PAS"));
        assert!(out.contains("dog=Rex (Shepherd) barks, score=0.91, caught=caught:division by zero, events=enter,handle,exit,finally"));
    }

    #[test]
    fn multifile_workspace_imports_and_stdlib() {
        let helper = r#"
import math, statistics

def summarize(values):
    return {
        "mean": round(statistics.mean(values), 2),
        "median": statistics.median(values),
        "root": round(math.sqrt(sum(values)), 2),
    }
"#;
        let main = r#"
import json, re, csv, datetime
from collections import Counter, defaultdict
from helpers import summarize

stats = summarize([4, 8, 12, 16])
m = re.search(r"SAP-(\d+)", "Ticket SAP-2027 ready")
rows = list(csv.DictReader("id,name\n1,HANA\n2,CAP"))
c = Counter(["a", "b", "a", "c", "a"])
dd = defaultdict(list)
dd["tags"].append("ai")
today = datetime.date.today().isoformat()

print(json.dumps({"stats": stats, "ticket": m.group(1), "csv_len": len(rows), "top": c.most_common(1)[0][0], "dd": dd["tags"], "today": today}))
"#;
        let res = run_python_workspace(
            &[py_file("helpers.py", helper), py_file("main.py", main)],
            None,
            &RuntimeContext::default(),
            None,
            None,
        );
        assert!(res.ok, "unexpected error: {:?}", res.error);
        let out = console_text(&res);
        let parsed: serde_json::Value = serde_json::from_str(out.trim()).expect("valid JSON");
        assert_eq!(parsed["stats"]["mean"], 10.0);
        assert_eq!(parsed["ticket"], "2027");
        assert_eq!(parsed["csv_len"], 2);
        assert_eq!(parsed["top"], "a");
        assert_eq!(parsed["dd"][0], "ai");
        assert_eq!(parsed["today"], "2027-01-01");
    }

    #[test]
    fn fuel_cap_halts_infinite_loop_deterministically() {
        let code = r#"
while True:
    try:
        pass
    except Exception:
        pass
"#;
        let ctx = RuntimeContext {
            max_fuel: Some(2_000),
            ..Default::default()
        };
        let res = run_python_workspace(&[py_file("main.py", code)], None, &ctx, None, None);
        assert!(!res.ok);
        assert!(
            res.error
                .as_deref()
                .is_some_and(|e| e.contains("SANDBOX_FUEL_LIMIT")),
            "expected fuel limit error, got {:?}",
            res.error
        );
        assert!(res.fuel_used > 2_000);
    }

    #[test]
    fn end_to_end_sap_hana_vector_engine_and_genai_hub_rag_pipeline() {
        let code = r#"
import json
from hdbcli import dbapi
from gen_ai_hub.proxy.native.openai import embeddings, chat
from gen_ai_hub.proxy.langchain.openai import ChatOpenAI, OpenAIEmbeddings

query = "How does SAP HANA Cloud Vector Engine calculate COSINE_SIMILARITY for embeddings?"
emb_resp = embeddings.create(model_name="text-embedding-3-small", input=query)
query_vec = emb_resp.data[0].embedding

with dbapi.connect(address="sandbox.hana.cloud.sap.internal", port=443, user="DBADMIN", password="pw") as conn:
    cur = conn.cursor()
    cur.execute(
        "SELECT TITLE, CONTENT, COSINE_SIMILARITY(EMBEDDING, TO_REAL_VECTOR(?)) AS SCORE "
        "FROM SAP_DOCS_VECTORS ORDER BY SCORE DESC LIMIT 2",
        (json.dumps(query_vec),),
    )
    hits = cur.fetchall()

context = "\n".join([f"- {title}: {content} (score={score:.3f})" for title, content, score in hits])
completion = chat.completions.create(
    model_name="gpt-4o",
    messages=[
        {"role": "system", "content": "Answer using the SAP HANA Cloud RAG context."},
        {"role": "user", "content": f"Context:\n{context}\n\nQuestion: {query}"},
    ],
    temperature=0.0,
)
answer = completion.choices[0].message.content

# Also verify LangChain proxy wrapper
lc_emb = OpenAIEmbeddings(proxy_model_name="text-embedding-3-small").embed_query(query)
lc_msg = ChatOpenAI(proxy_model_name="gpt-4o").invoke(f"Context:\n{context}")

print("TOP_TITLE:", hits[0][0])
print("TOP_SCORE:", round(hits[0][2], 3))
print("ANSWER:", answer)
print("LC_DIM:", len(lc_emb), "LC_OK:", "SAP Generative AI Hub" in lc_msg.content)
"#;
        let res = run_python_workspace(
            &[py_file("main.py", code)],
            None,
            &RuntimeContext::default(),
            None,
            None,
        );
        assert!(res.ok, "RAG pipeline failed: {:?}", res.error);
        let out = console_text(&res);
        assert!(
            out.contains("TOP_TITLE: SAP HANA Cloud Vector Engine"),
            "expected vector engine doc first, got:\n{out}"
        );
        assert!(out.contains("SAP Generative AI Hub (gpt-4o)"));
        assert!(out.contains("COSINE_SIMILARITY"));
        assert!(out.contains("LC_DIM: 8 LC_OK: True"));
        assert!(!out.contains("BTP"), "must never mention BTP in output");
    }

    #[test]
    fn hana_ml_dataframe_and_dml_workflow() {
        let code = r#"
from hana_ml import dataframe
from hdbcli import dbapi

cc = dataframe.ConnectionContext(address="sandbox.hana.cloud.sap.internal", port=443)
df = cc.table("/DMO/FLIGHT").filter("CARRIER_ID = 'LH'").select("CARRIER_ID", "CONNECTION_ID", "PRICE").sort("PRICE", desc=True)
collected = df.collect()
print("COUNT:", len(collected))
print("COLS:", df.columns)
print("FIRST:", collected[0]["CONNECTION_ID"], collected[0]["PRICE"])
print("TABLE:\n" + str(collected))

# Verify CREATE TABLE + INSERT + UPDATE + DELETE
conn = dbapi.connect()
cur = conn.cursor()
cur.execute("CREATE TABLE DEMO_NOTES (ID INTEGER, NOTE NVARCHAR(100))")
cur.execute("INSERT INTO DEMO_NOTES (ID, NOTE) VALUES (?, ?)", (1, "Hello SAP HANA Cloud"))
cur.execute("UPDATE DEMO_NOTES SET NOTE = ? WHERE ID = ?", ("Updated Note", 1))
cur.execute("SELECT ID, NOTE FROM DEMO_NOTES")
print("NOTE:", cur.fetchone())
cur.execute("DELETE FROM DEMO_NOTES WHERE ID = 1")
cur.execute("SELECT COUNT(*) FROM DEMO_NOTES")
print("REMAINING:", cur.fetchone()[0])
"#;
        let res = run_python_workspace(
            &[py_file("main.py", code)],
            None,
            &RuntimeContext::default(),
            None,
            None,
        );
        assert!(res.ok, "hana_ml failed: {:?}", res.error);
        let out = console_text(&res);
        assert!(out.contains("COUNT: 2"));
        assert!(out.contains("FIRST: 0402 745.0"));
        assert!(out.contains("NOTE: (1, 'Updated Note')"));
        assert!(out.contains("REMAINING: 0"));
    }

    #[test]
    fn cfenv_ai_core_sdk_and_cf_logging() {
        let code = r#"
import cfenv
from ai_core_sdk.ai_core_v2_client import AICoreV2Client
from sap.cf_logging import cf_logging

cf_logging.init()
logger = cf_logging.get_logger("rag-app")
logger.info("Starting SAP Business AI Platform worker")

env = cfenv.AppEnv()
hana_svc = env.get_service(label="hana")
creds = hana_svc.credentials
print("HANA_HOST:", creds["host"], "USER:", creds["user"])

client = AICoreV2Client(base_url="https://api.ai.sandbox.sap.internal/v2")
deps = client.deployment.query()
print("DEP_COUNT:", deps.count)
dep0 = client.deployment.get(deps.resources[0].id)
print("DEP_MODEL:", dep0.model_name, dep0.status)
"#;
        let res = run_python_workspace(
            &[py_file("main.py", code)],
            None,
            &RuntimeContext::default(),
            None,
            None,
        );
        assert!(res.ok, "cfenv/ai_core_sdk failed: {:?}", res.error);
        let out = console_text(&res);
        assert!(out.contains("HANA_HOST: sandbox.hana.cloud.sap.internal USER: DBADMIN"));
        assert!(out.contains("DEP_COUNT: 3"));
        assert!(out.contains("DEP_MODEL: gpt-4o RUNNING"));
        assert!(out.contains("Cloud Foundry runtime on SAP platform"));
    }

    struct MockMesh {
        seen_paths: Vec<String>,
    }

    impl VirtualMeshHandler for MockMesh {
        fn dispatch(
            &mut self,
            _destination_or_url: &str,
            req: VirtualHttpRequest,
        ) -> VirtualHttpResponse {
            self.seen_paths.push(format!("{} {}", req.method, req.path));
            if req.path == "/odata/v4/catalog/Books" && req.method == "GET" {
                VirtualHttpResponse::json_ok(serde_json::json!({
                    "value": [
                        {"ID": 201, "title": "Wuthering Heights", "stock": 12},
                        {"ID": 207, "title": "Jane Eyre", "stock": 11}
                    ]
                }))
            } else {
                VirtualHttpResponse::error(404, "NOT_FOUND", "Unknown path")
            }
        }
    }

    #[test]
    fn requests_dispatches_through_virtual_mesh_handler() {
        let code = r#"
import requests

resp = requests.get("http://mesh/odata/v4/catalog/Books", headers={"Accept": "application/json"})
data = resp.json()
print("STATUS:", resp.status_code, "OK:", resp.ok)
print("BOOK0:", data["value"][0]["title"], "COUNT:", len(data["value"]))
"#;
        let mut mesh = MockMesh {
            seen_paths: Vec::new(),
        };
        let res = run_python_workspace(
            &[py_file("main.py", code)],
            None,
            &RuntimeContext::default(),
            None,
            Some(&mut mesh),
        );
        assert!(res.ok, "requests mesh test failed: {:?}", res.error);
        assert_eq!(mesh.seen_paths, vec!["GET /odata/v4/catalog/Books"]);
        let out = console_text(&res);
        assert!(out.contains("STATUS: 200 OK: True"));
        assert!(out.contains("BOOK0: Wuthering Heights COUNT: 2"));
    }

    #[test]
    fn check_python_workspace_reports_syntax_errors_with_line_and_col() {
        let bad = "def broken(:\n    pass\n";
        let diags = check_python_workspace(&[py_file("bad.py", bad)]);
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].code, "PY_SYNTAX_ERROR");
        assert_eq!(diags[0].file, "bad.py");
        assert_eq!(diags[0].line, 1);
        assert!(diags[0].column >= 1);
    }

    #[test]
    fn hana_sql_aggregates_group_by_and_l2distance() {
        let code = r#"
from hdbcli import dbapi
from gen_ai_hub.proxy.native.openai import embeddings

conn = dbapi.connect()
cur = conn.cursor()
cur.execute(
    "SELECT CARRIER_ID, COUNT(*) AS CNT, AVG(PRICE) AS AVG_PRICE "
    "FROM /DMO/FLIGHT GROUP BY CARRIER_ID ORDER BY CNT DESC, CARRIER_ID ASC"
)
rows = cur.fetchall()
print("GROUPED:", rows[0][0], rows[0][1], round(rows[0][2], 1))

vec = embeddings.create(input="ABAP Cloud clean core RAP flight").data[0].embedding
cur.execute(
    "SELECT TITLE, L2DISTANCE(EMBEDDING, TO_REAL_VECTOR(?)) AS DIST "
    "FROM SAP_DOCS_VECTORS ORDER BY DIST ASC LIMIT 1",
    (vec,),
)
nearest = cur.fetchone()
print("NEAREST:", nearest[0])
"#;
        let res = run_python_workspace(
            &[py_file("main.py", code)],
            None,
            &RuntimeContext::default(),
            None,
            None,
        );
        assert!(res.ok, "aggregates/L2DISTANCE failed: {:?}", res.error);
        let out = console_text(&res);
        assert!(out.contains("GROUPED: LH 2 712.5"), "got:\n{out}");
        assert!(
            out.contains("NEAREST: Clean Core ABAP Cloud and RAP"),
            "got:\n{out}"
        );
    }

    #[test]
    fn args_kwargs_builtins_collections_and_custom_vcap() {
        let code = r#"
import cfenv, os

def pack(a, b=2, *args, **kwargs):
    return (a, b, sum(args), sorted(kwargs.items()))

extra = [3, 4]
kw = {"z": 9, "a": 1}
res = pack(1, 10, *extra, **kw)

words = ["hana", "cap", "abap", "ai"]
by_len = sorted(words, key=lambda w: len(w), reverse=True)
pairs = list(zip([1, 2], ["x", "y"]))
evens = list(filter(lambda n: n % 2 == 0, map(lambda n: n + 1, range(5))))

env = cfenv.AppEnv()
svc = env.get_service(name="custom-hana")
assert svc is not None
assert svc.credentials["host"] == "custom.hana.sap.internal"
assert os.getenv("CUSTOM_FLAG") == "enabled"

print("PACK:", res)
print("BY_LEN:", by_len[0], "PAIRS:", pairs, "EVENS:", evens)
"#;
        let mut ctx = RuntimeContext::default();
        ctx.env
            .insert("CUSTOM_FLAG".to_owned(), "enabled".to_owned());
        let custom_vcap = serde_json::json!({
            "hana": [{
                "name": "custom-hana",
                "label": "hana",
                "plan": "hdi-shared",
                "credentials": {"host": "custom.hana.sap.internal", "port": 443}
            }]
        });
        let res = run_python_workspace(
            &[py_file("main.py", code)],
            None,
            &ctx,
            Some(&custom_vcap),
            None,
        );
        assert!(res.ok, "args/kwargs/vcap test failed: {:?}", res.error);
        let out = console_text(&res);
        assert!(out.contains("PACK: (1, 10, 7, [('a', 1), ('z', 9)])"));
        assert!(out.contains("EVENS: [2, 4]"));
    }

    #[test]
    fn recursion_limit_and_requests_post_mesh() {
        let rec_code = "def boom(n):\n    return boom(n + 1)\nboom(0)\n";
        let res = run_python_workspace(
            &[py_file("main.py", rec_code)],
            None,
            &RuntimeContext::default(),
            None,
            None,
        );
        assert!(!res.ok);
        assert!(
            res.error
                .as_deref()
                .is_some_and(|e| e.contains("RecursionError"))
        );

        struct PostMesh;
        impl VirtualMeshHandler for PostMesh {
            fn dispatch(
                &mut self,
                _destination_or_url: &str,
                req: VirtualHttpRequest,
            ) -> VirtualHttpResponse {
                let parsed: serde_json::Value = req
                    .body
                    .as_deref()
                    .and_then(|b| serde_json::from_str(b).ok())
                    .unwrap_or_default();
                VirtualHttpResponse::json(
                    201,
                    serde_json::json!({
                        "created": true,
                        "method": req.method,
                        "top": req.query.get("$top"),
                        "payload": parsed
                    }),
                )
            }
        }

        let post_code = r#"
import requests
r = requests.post(
    "http://mesh/odata/v4/catalog/Orders",
    params={"$top": "5"},
    json={"book_ID": 201, "quantity": 3}
)
body = r.json()
print("POST:", r.status_code, body["created"], body["top"], body["payload"]["quantity"])
"#;
        let mut mesh = PostMesh;
        let post_res = run_python_workspace(
            &[py_file("main.py", post_code)],
            None,
            &RuntimeContext::default(),
            None,
            Some(&mut mesh),
        );
        assert!(post_res.ok, "POST mesh failed: {:?}", post_res.error);
        assert!(console_text(&post_res).contains("POST: 201 True 5 3"));
    }
}
