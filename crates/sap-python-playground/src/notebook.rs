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
use crate::value::{EnvFrame, PyValue, dict_get};
use crate::vm::Vm;
use sap_playground_core::{
    DiagnosticSeverity, NotebookCellInput, NotebookCellKind, NotebookCellResult,
    NotebookChartOutput, NotebookTableOutput, PlaygroundDiagnostic, RuntimeContext,
    VirtualMeshHandler, WorkspaceFile, validate_workspace,
};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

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
        return NotebookExecutionResult {
            ok: false,
            cells: Vec::new(),
            total_fuel_used: 0,
            diagnostics: vec![PlaygroundDiagnostic {
                code: "SANDBOX_LIMIT".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: msg,
                file: "notebook.ipynb".to_owned(),
                line: 1,
                column: 1,
                end_line: None,
                end_column: None,
                quick_fix: None,
            }],
        };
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
        let program = match parse(&cell.source) {
            Ok(p) => p,
            Err(err) => {
                let diag = err.into_diagnostic(&cell_file);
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
                    stdout: Vec::new(),
                    result_text: None,
                    tables: Vec::new(),
                    charts: Vec::new(),
                    error: Some(tb),
                    fuel_used: vm.fuel.used().saturating_sub(fuel_before),
                });
                overall_ok = false;
                break;
            }
        };

        match vm.exec_cell(&program, &globals) {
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

                // Include any charts emitted via plot_bar / plot_line during the cell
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
            Err(exc) => {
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
