//! Stateful Jupyter-style Python Notebook kernel & nbformat v4 `.ipynb` parser.
//!
//! Executes notebook cells sequentially against a single persistent `Vm` instance so
//! Python variables, imports, SAP HANA Cloud SQL/Vector tables, and RDF Knowledge Graph
//! triples persist across cells, while extracting rich `NotebookTableOutput` and
//! `NotebookChartOutput` display payloads.

use crate::agents_shims::Rpt1ResultData;
use crate::ml_algorithms::{
    ChartSpecData, DfData, FeatureImportanceData, HanaDfSpec, UnifiedReportData,
};
use crate::parser::parse;
use crate::value::{EnvFrame, PyException, PyValue, dict_get};
use crate::vm::Vm;
use sap_playground_core::{
    ConsoleLevel, DiagnosticSeverity, MAX_WORKSPACE_SOURCE_BYTES, NotebookCellInput,
    NotebookCellKind, NotebookCellResult, NotebookChartOutput, NotebookTableOutput,
    PlaygroundDiagnostic, RuntimeContext, VirtualMeshHandler, WorkspaceFile, validate_workspace,
};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::cell::RefCell;
use std::rc::Rc;

/// Maximum number of cells permitted in a single sandbox notebook execution.
pub const MAX_NOTEBOOK_CELLS: usize = 200;

/// Maximum recursive `%run` depth to prevent circular notebook/script loops.
const MAX_MAGIC_RUN_DEPTH: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotebookExecutionResult {
    pub ok: bool,
    pub cells: Vec<NotebookCellResult>,
    pub total_fuel_used: u64,
    pub diagnostics: Vec<PlaygroundDiagnostic>,
}

/// Parses a standard nbformat v4 `.ipynb` JSON document into `NotebookCellInput` cells.
pub fn parse_ipynb(json_str: &str) -> Result<Vec<NotebookCellInput>, String> {
    let root: JsonValue =
        serde_json::from_str(json_str).map_err(|e| format!("Invalid .ipynb JSON: {e}"))?;
    let cells_arr = root
        .get("cells")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Invalid .ipynb document: missing top-level 'cells' array".to_owned())?;

    let mut out = Vec::with_capacity(cells_arr.len());
    for (idx, cell) in cells_arr.iter().enumerate() {
        let cell_type = cell
            .get("cell_type")
            .and_then(|v| v.as_str())
            .unwrap_or("code");
        let kind = match cell_type {
            "code" => NotebookCellKind::Code,
            "markdown" | "raw" => NotebookCellKind::Markdown,
            other => {
                return Err(format!(
                    "Unsupported .ipynb cell_type '{other}' at cell index {idx}"
                ));
            }
        };
        let id = cell
            .get("id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("cell-{}", idx + 1));

        let source = match cell.get("source") {
            Some(JsonValue::String(s)) => s.clone(),
            Some(JsonValue::Array(lines)) => {
                let mut buf = String::new();
                for line in lines {
                    if let Some(s) = line.as_str() {
                        buf.push_str(s);
                    }
                }
                buf
            }
            _ => String::new(),
        };

        out.push(NotebookCellInput { id, kind, source });
    }
    Ok(out)
}

/// Executes a sequence of Jupyter-style notebook cells inside one persistent Python VM,
/// preserving Python globals, imports, SAP HANA Cloud tables, and Knowledge Graph triples
/// across cells.
pub fn run_python_notebook(
    files: &[WorkspaceFile],
    cells: &[NotebookCellInput],
    run_up_to: Option<usize>,
    ctx: &RuntimeContext,
    vcap_services: Option<&serde_json::Value>,
    mesh: Option<&mut dyn VirtualMeshHandler>,
) -> NotebookExecutionResult {
    if !files.is_empty()
        && let Err(err) = validate_workspace(files)
    {
        let msg = err.to_string();
        let code = if msg.contains("SANDBOX_LIMIT_FILES") {
            "SANDBOX_LIMIT_FILES"
        } else if msg.contains("SANDBOX_LIMIT_SIZE") {
            "SANDBOX_LIMIT_SIZE"
        } else {
            "SANDBOX_LIMIT"
        };
        return limit_error_result(code, msg);
    }

    if cells.len() > MAX_NOTEBOOK_CELLS {
        return limit_error_result(
            "SANDBOX_LIMIT_FILES",
            format!(
                "SANDBOX_LIMIT_FILES: notebook has {} cells (max {MAX_NOTEBOOK_CELLS})",
                cells.len()
            ),
        );
    }

    let files_bytes: usize = files.iter().map(|f| f.name.len() + f.content.len()).sum();
    let cells_bytes: usize = cells.iter().map(|c| c.id.len() + c.source.len()).sum();
    let total_bytes = files_bytes.saturating_add(cells_bytes);
    if total_bytes > MAX_WORKSPACE_SOURCE_BYTES {
        return limit_error_result(
            "SANDBOX_LIMIT_SIZE",
            format!(
                "SANDBOX_LIMIT_SIZE: notebook + workspace has {total_bytes} bytes (max {MAX_WORKSPACE_SOURCE_BYTES})"
            ),
        );
    }

    let mut vm = Vm::new(files, ctx.clone(), vcap_services, mesh);
    let globals = EnvFrame::new(None);
    globals
        .borrow_mut()
        .vars
        .insert("__name__".to_owned(), PyValue::Str("__main__".to_owned()));

    let mut results = Vec::new();
    let mut diagnostics = Vec::new();
    let mut overall_ok = true;
    let mut exec_counter = 0usize;

    for (cell_idx, cell) in cells.iter().enumerate() {
        if let Some(limit_idx) = run_up_to
            && cell_idx > limit_idx
        {
            break;
        }

        if cell.kind == NotebookCellKind::Markdown {
            results.push(NotebookCellResult {
                id: cell.id.clone(),
                kind: NotebookCellKind::Markdown,
                execution_count: None,
                ok: true,
                stdout: Vec::new(),
                result_text: None,
                tables: Vec::new(),
                charts: Vec::new(),
                error: None,
                fuel_used: 0,
            });
            continue;
        }

        exec_counter += 1;
        let fuel_before = vm.fuel.used();
        let console_before = vm.console.entries().len();
        vm.pending_charts.clear();

        let cell_file = format!("cell[{}]:{}", exec_counter, cell.id);
        match execute_cell_with_magics(&mut vm, &globals, &cell.source, &cell_file, 0) {
            Ok(last_val) => {
                let stdout: Vec<String> = vm.console.entries()[console_before..]
                    .iter()
                    .map(|e| e.text.clone())
                    .collect();
                let mut tables = Vec::new();
                let mut charts = Vec::new();
                let mut result_text = None;

                if let Some(val) = last_val
                    && !matches!(val, PyValue::None)
                {
                    let is_rich = extract_rich_outputs(&val, &mut tables, &mut charts);
                    let rendered = if is_rich {
                        vm.py_str(&val).unwrap_or_else(|_| val.to_str_basic())
                    } else {
                        vm.py_repr(&val).unwrap_or_else(|_| val.to_repr_basic())
                    };
                    result_text = Some(rendered);
                }

                // Include any charts emitted via plot_bar / plot_line / EDAVisualizer during the cell
                for pending in vm.pending_charts.drain(..) {
                    let already = charts.iter().any(|c| {
                        c.title == pending.title
                            && c.kind == pending.kind
                            && c.series.len() == pending.series.len()
                    });
                    if !already {
                        charts.push(pending);
                    }
                }

                results.push(NotebookCellResult {
                    id: cell.id.clone(),
                    kind: NotebookCellKind::Code,
                    execution_count: Some(exec_counter),
                    ok: true,
                    stdout,
                    result_text,
                    tables,
                    charts,
                    error: None,
                    fuel_used: vm.fuel.used().saturating_sub(fuel_before),
                });
            }
            Err(CellExecError::Syntax(diag)) => {
                let diag = *diag;
                let stdout: Vec<String> = vm.console.entries()[console_before..]
                    .iter()
                    .map(|e| e.text.clone())
                    .collect();
                let tb = format!(
                    "Traceback (most recent call last):\n  Cell [{}], line {}, col {}\nSyntaxError: {}",
                    exec_counter, diag.line, diag.column, diag.message
                );
                diagnostics.push(diag);
                results.push(NotebookCellResult {
                    id: cell.id.clone(),
                    kind: NotebookCellKind::Code,
                    execution_count: Some(exec_counter),
                    ok: false,
                    stdout,
                    result_text: None,
                    tables: Vec::new(),
                    charts: Vec::new(),
                    error: Some(tb),
                    fuel_used: vm.fuel.used().saturating_sub(fuel_before),
                });
                overall_ok = false;
                break;
            }
            Err(CellExecError::Runtime(exc)) => {
                let stdout: Vec<String> = vm.console.entries()[console_before..]
                    .iter()
                    .map(|e| e.text.clone())
                    .collect();
                let line = exc.line.unwrap_or(1);
                let col = exc.col.unwrap_or(1);
                let tb = format!(
                    "Traceback (most recent call last):\n  Cell [{}], line {}\n{}: {}",
                    exec_counter, line, exc.exc_type, exc.message
                );
                diagnostics.push(PlaygroundDiagnostic {
                    code: if exc.is_sandbox_error {
                        "SANDBOX_LIMIT".to_owned()
                    } else {
                        format!("PY_{}", exc.exc_type.to_ascii_uppercase())
                    },
                    severity: DiagnosticSeverity::Error,
                    message: exc.format_display(),
                    file: cell_file,
                    line,
                    column: col,
                    end_line: None,
                    end_column: None,
                    quick_fix: None,
                });
                results.push(NotebookCellResult {
                    id: cell.id.clone(),
                    kind: NotebookCellKind::Code,
                    execution_count: Some(exec_counter),
                    ok: false,
                    stdout,
                    result_text: None,
                    tables: Vec::new(),
                    charts: Vec::new(),
                    error: Some(tb),
                    fuel_used: vm.fuel.used().saturating_sub(fuel_before),
                });
                overall_ok = false;
                break;
            }
        }
    }

    NotebookExecutionResult {
        ok: overall_ok,
        cells: results,
        total_fuel_used: vm.fuel.used(),
        diagnostics,
    }
}

fn limit_error_result(code: &str, message: String) -> NotebookExecutionResult {
    NotebookExecutionResult {
        ok: false,
        cells: Vec::new(),
        total_fuel_used: 0,
        diagnostics: vec![PlaygroundDiagnostic {
            code: code.to_owned(),
            severity: DiagnosticSeverity::Error,
            message,
            file: "notebook.ipynb".to_owned(),
            line: 1,
            column: 1,
            end_line: None,
            end_column: None,
            quick_fix: None,
        }],
    }
}

enum CellExecError {
    Syntax(Box<PlaygroundDiagnostic>),
    Runtime(PyException),
}

enum CellStep {
    Code(String),
    RunFile(String),
}

/// Preprocesses IPython cell/line magics (`%run`, `%env`, `%matplotlib`, `%load_ext`,
/// `%%capture`, `!pip install ...`) into executable steps without mutating lines inside
/// triple-quoted string literals.
fn preprocess_cell_source(source: &str) -> Vec<CellStep> {
    let mut steps: Vec<CellStep> = Vec::new();
    let mut code_lines: Vec<String> = Vec::new();
    let mut in_triple_quote: Option<&'static str> = None;
    let mut seen_non_empty = false;
    let mut skip_shell_cell = false;

    for raw_line in source.lines() {
        if skip_shell_cell {
            code_lines.push("pass".to_owned());
            continue;
        }
        let trimmed = raw_line.trim();
        let indent_len = raw_line.len() - raw_line.trim_start().len();
        let indent = &raw_line[..indent_len];

        if in_triple_quote.is_none() {
            if !seen_non_empty && !trimmed.is_empty() {
                seen_non_empty = true;
                if let Some(rest) = trimmed.strip_prefix("%%") {
                    let magic_name = rest
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if matches!(magic_name.as_str(), "bash" | "sh" | "script") {
                        skip_shell_cell = true;
                    }
                    code_lines.push(format!("{indent}pass"));
                    continue;
                }
            }

            if trimmed.starts_with('%') || trimmed.starts_with('!') {
                if let Some(target) = parse_percent_run(trimmed) {
                    if !code_lines.is_empty() {
                        steps.push(CellStep::Code(code_lines.join("\n")));
                        code_lines.clear();
                    }
                    steps.push(CellStep::RunFile(target));
                    continue;
                }
                if let Some((key, val)) = parse_percent_env(trimmed) {
                    let k_json =
                        serde_json::to_string(&key).unwrap_or_else(|_| format!("\"{key}\""));
                    let v_json =
                        serde_json::to_string(&val).unwrap_or_else(|_| format!("\"{val}\""));
                    code_lines.push(format!(
                        "{indent}__import__('os').environ[{k_json}] = {v_json}"
                    ));
                    continue;
                }
                if let Some(rest) = trimmed
                    .strip_prefix("%time ")
                    .or_else(|| trimmed.strip_prefix("%timeit "))
                {
                    code_lines.push(format!("{indent}{rest}"));
                    continue;
                }
                // Handle %matplotlib inline, %load_ext ..., !pip install ..., etc. cleanly
                code_lines.push(format!("{indent}pass"));
                continue;
            }
        }

        // Track triple-quote delimiters so `%` / `!` inside multiline strings are untouched
        update_triple_quote_state(raw_line, &mut in_triple_quote);
        code_lines.push(raw_line.to_owned());
    }

    if !code_lines.is_empty() {
        steps.push(CellStep::Code(code_lines.join("\n")));
    }
    steps
}

fn update_triple_quote_state(line: &str, state: &mut Option<&'static str>) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if state.is_none() && bytes[i] == b'#' {
            break;
        }
        if &bytes[i..i + 3] == b"\"\"\"" {
            match *state {
                None => *state = Some("\"\"\""),
                Some("\"\"\"") => *state = None,
                _ => {}
            }
            i += 3;
            continue;
        }
        if &bytes[i..i + 3] == b"'''" {
            match *state {
                None => *state = Some("'''"),
                Some("'''") => *state = None,
                _ => {}
            }
            i += 3;
            continue;
        }
        i += 1;
    }
}

fn parse_percent_run(trimmed: &str) -> Option<String> {
    let rest = trimmed
        .strip_prefix("%run ")
        .or_else(|| trimmed.strip_prefix("%run\t"))?
        .trim();
    if rest.is_empty() {
        return None;
    }
    // Skip optional flags like `-i`, `-e`, `-n`
    let mut remaining = rest;
    while remaining.starts_with('-') {
        let idx = remaining.find(char::is_whitespace)?;
        remaining = remaining[idx..].trim_start();
    }
    let target = if let Some(inner) = remaining.strip_prefix('"') {
        inner.split('"').next().unwrap_or("").trim()
    } else if let Some(inner) = remaining.strip_prefix('\'') {
        inner.split('\'').next().unwrap_or("").trim()
    } else {
        remaining
            .split('#')
            .next()
            .unwrap_or("")
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim()
    };
    if target.is_empty() {
        None
    } else {
        Some(target.to_owned())
    }
}

fn parse_percent_env(trimmed: &str) -> Option<(String, String)> {
    let rest = trimmed
        .strip_prefix("%env ")
        .or_else(|| trimmed.strip_prefix("%env\t"))?
        .trim();
    if rest.is_empty() {
        return None;
    }
    let (k, v) = if let Some((k, v)) = rest.split_once('=') {
        (k.trim(), v.trim())
    } else if let Some((k, v)) = rest.split_once(char::is_whitespace) {
        (k.trim(), v.trim())
    } else {
        return None;
    };
    if k.is_empty() {
        return None;
    }
    let clean_v = v
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(v);
    Some((k.to_owned(), clean_v.to_owned()))
}

fn execute_cell_with_magics(
    vm: &mut Vm<'_>,
    globals: &Rc<RefCell<EnvFrame>>,
    source: &str,
    cell_file: &str,
    depth: usize,
) -> Result<Option<PyValue>, CellExecError> {
    if depth > MAX_MAGIC_RUN_DEPTH {
        return Err(CellExecError::Runtime(PyException::new(
            "RecursionError",
            format!("Maximum %run nesting depth ({MAX_MAGIC_RUN_DEPTH}) exceeded"),
        )));
    }
    let steps = preprocess_cell_source(source);
    let mut last_val: Option<PyValue> = None;

    for step in steps {
        match step {
            CellStep::Code(code) => {
                let program = parse(&code)
                    .map_err(|e| CellExecError::Syntax(Box::new(e.into_diagnostic(cell_file))))?;
                let val = vm
                    .exec_cell(&program, globals)
                    .map_err(CellExecError::Runtime)?;
                if val.is_some() {
                    last_val = val;
                }
            }
            CellStep::RunFile(target) => {
                let Some(resolved_key) = vm.vfs_resolve_key(&target) else {
                    vm.console.push(
                        ConsoleLevel::Info,
                        format!(
                            "[notebook] %run target '{target}' not found in workspace; skipping"
                        ),
                    );
                    continue;
                };
                let content = vm
                    .vfs_files
                    .borrow()
                    .get(&resolved_key)
                    .cloned()
                    .unwrap_or_default();
                if resolved_key.to_ascii_lowercase().ends_with(".ipynb") {
                    let sub_cells = parse_ipynb(&content).map_err(|e| {
                        CellExecError::Runtime(PyException::new(
                            "RuntimeError",
                            format!("%run failed to parse '{target}': {e}"),
                        ))
                    })?;
                    for (idx, sub_cell) in sub_cells.iter().enumerate() {
                        if sub_cell.kind != NotebookCellKind::Code {
                            continue;
                        }
                        let sub_file = format!("{resolved_key}:cell[{}]", idx + 1);
                        let v = execute_cell_with_magics(
                            vm,
                            globals,
                            &sub_cell.source,
                            &sub_file,
                            depth + 1,
                        )?;
                        if v.is_some() {
                            last_val = v;
                        }
                    }
                } else {
                    let v =
                        execute_cell_with_magics(vm, globals, &content, &resolved_key, depth + 1)?;
                    if v.is_some() {
                        last_val = v;
                    }
                }
            }
        }
    }

    Ok(last_val)
}

fn extract_rich_outputs(
    val: &PyValue,
    tables: &mut Vec<NotebookTableOutput>,
    charts: &mut Vec<NotebookChartOutput>,
) -> bool {
    match val {
        PyValue::Instance(inst) => {
            let Some(rc) = inst.borrow().native_data.clone() else {
                return false;
            };
            let g = rc.borrow();
            if let Some(df) = g.downcast_ref::<DfData>() {
                tables.push(df.to_notebook_table());
                return true;
            }
            if let Some(spec) = g.downcast_ref::<HanaDfSpec>() {
                if let Ok(df) = spec.collect_df_data() {
                    tables.push(df.to_notebook_table());
                    return true;
                }
                return false;
            }
            if let Some(ur) = g.downcast_ref::<UnifiedReportData>() {
                if let Some(sum) = &ur.summary {
                    tables.push(sum.to_notebook_table());
                }
                if let Some(chart) = &ur.chart {
                    charts.push(chart.clone());
                }
                return true;
            }
            if let Some(fi) = g.downcast_ref::<FeatureImportanceData>() {
                tables.push(fi.table.to_notebook_table());
                charts.push(fi.chart.clone());
                return true;
            }
            if let Some(rpt) = g.downcast_ref::<Rpt1ResultData>() {
                tables.push(rpt.df.to_notebook_table());
                return true;
            }
            if let Some(cs) = g.downcast_ref::<ChartSpecData>() {
                charts.push(cs.chart.clone());
                return true;
            }
            false
        }
        PyValue::List(lst) => {
            let items = lst.borrow();
            if items.is_empty() || !items.iter().all(|v| matches!(v, PyValue::Dict(_))) {
                return false;
            }
            let mut columns: Vec<String> = Vec::new();
            for item in items.iter() {
                if let PyValue::Dict(d) = item {
                    for (k, _) in d.borrow().iter() {
                        let ks = k.to_str_basic();
                        if !columns.iter().any(|c| c == &ks) {
                            columns.push(ks);
                        }
                    }
                }
            }
            if columns.is_empty() {
                return false;
            }
            let total = items.len();
            let mut rows = Vec::with_capacity(total.min(200));
            for item in items.iter().take(200) {
                if let PyValue::Dict(d) = item {
                    let entries = d.borrow();
                    let row: Vec<JsonValue> = columns
                        .iter()
                        .map(|c| {
                            let v = dict_get(&entries, &PyValue::Str(c.clone()))
                                .unwrap_or(PyValue::None);
                            v.to_json()
                                .unwrap_or_else(|_| JsonValue::String(v.to_str_basic()))
                        })
                        .collect();
                    rows.push(row);
                }
            }
            tables.push(NotebookTableOutput {
                title: None,
                columns,
                rows,
                total_rows: Some(total),
            });
            true
        }
        _ => false,
    }
}
