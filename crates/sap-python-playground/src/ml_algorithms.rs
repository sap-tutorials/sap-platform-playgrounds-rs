//! Pure-Rust SAP HANA Cloud `hana_ml` PAL algorithms & visualizers, plus `pandas` and `numpy`
//! educational shims for offline `wasm32-unknown-unknown` execution.
//!
//! Includes:
//! - `hana_ml.visualizers.unified_report.UnifiedReport`
//! - `hana_ml.algorithms.pal.partition.train_test_split`
//! - `hana_ml.algorithms.pal.trees.RDTClassifier` & `HybridGradientBoostingClassifier`
//! - `pandas` (`DataFrame`, `Series`)
//! - `numpy` (`array`, `dot`, `linalg.norm`, `mean`, `std`, `sum`, `min`, `max`, `zeros`, `ones`)

use crate::hana_sql::HanaDatabase;
use crate::value::{PyClass, PyException, PyInstance, PyModule, PyValue, dict_get, dict_set};
use crate::vm::Vm;
use sap_playground_core::{
    ConsoleLevel, NotebookChartOutput, NotebookChartSeries, NotebookTableOutput, SeedTable,
};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::rc::Rc;

// ==================== Shared DataFrame / Series / Chart Native Data ====================

#[derive(Clone)]
pub(crate) struct HanaDfSpec {
    pub db: Rc<RefCell<HanaDatabase>>,
    pub base_table: Option<String>,
    pub base_sql: Option<String>,
    pub inline_table: Option<SeedTable>,
    pub select_cols: Option<Vec<String>>,
    pub filters: Vec<String>,
    pub order_by: Vec<(String, bool)>,
    pub limit: Option<usize>,
    pub rename_map: BTreeMap<String, String>,
    pub drop_cols: Vec<String>,
    pub dropna_how: Option<String>,
    pub dropna_subset: Option<Vec<String>>,
    pub fillna_val: Option<PyValue>,
    pub fillna_subset: Option<Vec<String>>,
}

impl HanaDfSpec {
    pub fn from_table(db: Rc<RefCell<HanaDatabase>>, table: String) -> Self {
        Self {
            db,
            base_table: Some(table),
            base_sql: None,
            inline_table: None,
            select_cols: None,
            filters: Vec::new(),
            order_by: Vec::new(),
            limit: None,
            rename_map: BTreeMap::new(),
            drop_cols: Vec::new(),
            dropna_how: None,
            dropna_subset: None,
            fillna_val: None,
            fillna_subset: None,
        }
    }

    pub fn from_sql(db: Rc<RefCell<HanaDatabase>>, sql: String) -> Self {
        Self {
            db,
            base_table: None,
            base_sql: Some(sql),
            inline_table: None,
            select_cols: None,
            filters: Vec::new(),
            order_by: Vec::new(),
            limit: None,
            rename_map: BTreeMap::new(),
            drop_cols: Vec::new(),
            dropna_how: None,
            dropna_subset: None,
            fillna_val: None,
            fillna_subset: None,
        }
    }

    pub fn from_inline(db: Rc<RefCell<HanaDatabase>>, table: SeedTable) -> Self {
        let name = table.name.clone();
        Self {
            db,
            base_table: Some(name),
            base_sql: None,
            inline_table: Some(table),
            select_cols: None,
            filters: Vec::new(),
            order_by: Vec::new(),
            limit: None,
            rename_map: BTreeMap::new(),
            drop_cols: Vec::new(),
            dropna_how: None,
            dropna_subset: None,
            fillna_val: None,
            fillna_subset: None,
        }
    }

    pub fn build_sql(&self) -> String {
        if let Some(raw_sql) = &self.base_sql
            && self.select_cols.is_none()
            && self.filters.is_empty()
            && self.order_by.is_empty()
            && self.limit.is_none()
        {
            return raw_sql.clone();
        }
        let cols = match &self.select_cols {
            Some(c) if !c.is_empty() => c
                .iter()
                .map(|x| format!("\"{}\"", x.trim().trim_matches('"')))
                .collect::<Vec<_>>()
                .join(", "),
            _ => "*".to_owned(),
        };
        let from_part = match &self.base_table {
            Some(t) => format_hana_table_ref(t),
            None => {
                return self
                    .base_sql
                    .clone()
                    .unwrap_or_else(|| "SELECT 1".to_owned());
            }
        };
        let mut sql = format!("SELECT {cols} FROM {from_part}");
        if !self.filters.is_empty() {
            let cond = self
                .filters
                .iter()
                .map(|f| format!("({f})"))
                .collect::<Vec<_>>()
                .join(" AND ");
            sql.push_str(&format!(" WHERE {cond}"));
        }
        if !self.order_by.is_empty() {
            let ob = self
                .order_by
                .iter()
                .map(|(col, desc)| {
                    if *desc {
                        format!("\"{col}\" DESC")
                    } else {
                        format!("\"{col}\" ASC")
                    }
                })
                .collect::<Vec<_>>()
                .join(", ");
            sql.push_str(&format!(" ORDER BY {ob}"));
        }
        if let Some(lim) = self.limit {
            sql.push_str(&format!(" LIMIT {lim}"));
        }
        sql
    }

    pub fn collect_df_data(&self) -> Result<DfData, PyException> {
        let sql = self.build_sql();
        let res = if let Some(inline) = &self.inline_table {
            self.db
                .borrow_mut()
                .execute_with_inline_table(inline, &sql, &[])
                .map_err(|e| PyException::new("RuntimeError", e))?
        } else {
            self.db
                .borrow_mut()
                .execute(&sql, &[])
                .map_err(|e| PyException::new("RuntimeError", e))?
        };
        let mut columns = res.columns;
        let mut rows: Vec<Vec<PyValue>> = res
            .rows
            .iter()
            .map(|r| r.iter().map(PyValue::from_sql).collect())
            .collect();

        // Apply drop columns
        if !self.drop_cols.is_empty() {
            let keep_indices: Vec<usize> = columns
                .iter()
                .enumerate()
                .filter(|(_, c)| !self.drop_cols.iter().any(|d| d.eq_ignore_ascii_case(c)))
                .map(|(i, _)| i)
                .collect();
            columns = keep_indices.iter().map(|&i| columns[i].clone()).collect();
            rows = rows
                .into_iter()
                .map(|r| {
                    keep_indices
                        .iter()
                        .map(|&i| r.get(i).cloned().unwrap_or(PyValue::None))
                        .collect()
                })
                .collect();
        }

        // Apply dropna
        if let Some(how) = &self.dropna_how {
            let check_indices: Vec<usize> = match &self.dropna_subset {
                Some(sub) if !sub.is_empty() => sub
                    .iter()
                    .filter_map(|s| columns.iter().position(|c| c.eq_ignore_ascii_case(s)))
                    .collect(),
                _ => (0..columns.len()).collect(),
            };
            let drop_all = how.eq_ignore_ascii_case("all");
            rows.retain(|r| {
                if check_indices.is_empty() {
                    return true;
                }
                if drop_all {
                    check_indices
                        .iter()
                        .any(|&ci| !matches!(r.get(ci), None | Some(PyValue::None)))
                } else {
                    check_indices
                        .iter()
                        .all(|&ci| !matches!(r.get(ci), None | Some(PyValue::None)))
                }
            });
        }

        // Apply fillna
        if let Some(fill_v) = &self.fillna_val {
            let target_indices: Vec<usize> = match &self.fillna_subset {
                Some(sub) if !sub.is_empty() => sub
                    .iter()
                    .filter_map(|s| columns.iter().position(|c| c.eq_ignore_ascii_case(s)))
                    .collect(),
                _ => (0..columns.len()).collect(),
            };
            for row in &mut rows {
                for &ci in &target_indices {
                    if ci < row.len() && matches!(row[ci], PyValue::None) {
                        let replacement = if let PyValue::Dict(d) = fill_v {
                            dict_get(&d.borrow(), &PyValue::Str(columns[ci].clone()))
                                .unwrap_or(PyValue::None)
                        } else {
                            fill_v.clone()
                        };
                        row[ci] = replacement;
                    }
                }
            }
        }

        // Apply rename_columns
        if !self.rename_map.is_empty() {
            for col in &mut columns {
                if let Some((_, new_name)) = self
                    .rename_map
                    .iter()
                    .find(|(old, _)| old.eq_ignore_ascii_case(col))
                {
                    *col = new_name.clone();
                }
            }
        }

        Ok(DfData {
            columns,
            rows,
            title: self.base_table.clone(),
        })
    }

    pub fn compute_describe_seed_table(&self) -> Result<SeedTable, PyException> {
        let df = self.collect_df_data()?;
        let cols: Vec<String> = [
            "column", "count", "unique", "nulls", "mean", "std", "min", "median", "max",
        ]
        .into_iter()
        .map(ToOwned::to_owned)
        .collect();
        let mut rows = Vec::with_capacity(df.columns.len());
        for (ci, col) in df.columns.iter().enumerate() {
            let mut count = 0i64;
            let mut nulls = 0i64;
            let mut distinct: Vec<PyValue> = Vec::new();
            let mut nums: Vec<f64> = Vec::new();
            for row in &df.rows {
                let v = row.get(ci).cloned().unwrap_or(PyValue::None);
                if matches!(v, PyValue::None) {
                    nulls += 1;
                    continue;
                }
                count += 1;
                if !distinct.iter().any(|d| d.py_eq(&v)) {
                    distinct.push(v.clone());
                }
                if let Some(f) = v.as_float()
                    && !matches!(v, PyValue::Bool(_))
                {
                    nums.push(f);
                }
            }
            nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
            let mut r = BTreeMap::new();
            r.insert("column".to_owned(), serde_json::json!(col));
            r.insert("count".to_owned(), serde_json::json!(count));
            r.insert(
                "unique".to_owned(),
                serde_json::json!(distinct.len() as i64),
            );
            r.insert("nulls".to_owned(), serde_json::json!(nulls));
            if nums.is_empty() {
                r.insert("mean".to_owned(), serde_json::Value::Null);
                r.insert("std".to_owned(), serde_json::Value::Null);
                r.insert("min".to_owned(), serde_json::Value::Null);
                r.insert("median".to_owned(), serde_json::Value::Null);
                r.insert("max".to_owned(), serde_json::Value::Null);
            } else {
                let mean = nums.iter().sum::<f64>() / nums.len() as f64;
                let std = compute_std(&nums, false);
                let mid = nums.len() / 2;
                let median = if nums.len() % 2 == 1 {
                    nums[mid]
                } else {
                    (nums[mid - 1] + nums[mid]) / 2.0
                };
                let round4 = |x: f64| (x * 10_000.0).round() / 10_000.0;
                r.insert("mean".to_owned(), serde_json::json!(round4(mean)));
                r.insert("std".to_owned(), serde_json::json!(round4(std)));
                r.insert("min".to_owned(), serde_json::json!(round4(nums[0])));
                r.insert("median".to_owned(), serde_json::json!(round4(median)));
                r.insert(
                    "max".to_owned(),
                    serde_json::json!(round4(nums[nums.len() - 1])),
                );
            }
            rows.push(r);
        }
        Ok(SeedTable {
            name: "__DESCRIBE_RESULT__".to_owned(),
            columns: cols,
            rows,
        })
    }

    pub fn infer_table_structure(&self) -> Result<BTreeMap<String, String>, PyException> {
        let df = self.collect_df_data()?;
        let mut out = BTreeMap::new();
        for (ci, col) in df.columns.iter().enumerate() {
            let mut has_str = false;
            let mut has_float = false;
            let mut has_int = false;
            let mut has_bool = false;
            for row in &df.rows {
                match row.get(ci) {
                    Some(PyValue::Str(_)) => has_str = true,
                    Some(PyValue::Float(_)) => has_float = true,
                    Some(PyValue::Int(_)) => has_int = true,
                    Some(PyValue::Bool(_)) => has_bool = true,
                    _ => {}
                }
            }
            let ty = if has_str {
                "NVARCHAR(5000)"
            } else if has_float {
                "DOUBLE"
            } else if has_int {
                "INTEGER"
            } else if has_bool {
                "BOOLEAN"
            } else {
                "NVARCHAR(5000)"
            };
            out.insert(col.clone(), ty.to_owned());
        }
        Ok(out)
    }
}

fn format_hana_table_ref(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((schema, tbl)) = trimmed.split_once('.') {
        let s = schema.trim().trim_matches('"');
        let t = tbl.trim().trim_matches('"');
        format!("\"{s}\".\"{t}\"")
    } else {
        format!("\"{}\"", trimmed.trim_matches('"'))
    }
}

#[derive(Clone)]
pub(crate) struct DfData {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<PyValue>>,
    pub title: Option<String>,
}

impl DfData {
    pub fn col_index(&self, name: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|c| c.eq_ignore_ascii_case(name))
    }

    pub fn row_to_dict(&self, row_idx: usize) -> PyValue {
        let mut entries = Vec::with_capacity(self.columns.len());
        for (c_idx, col) in self.columns.iter().enumerate() {
            let val = self.rows[row_idx]
                .get(c_idx)
                .cloned()
                .unwrap_or(PyValue::None);
            entries.push((PyValue::Str(col.clone()), val));
        }
        PyValue::dict(entries)
    }

    pub fn to_notebook_table(&self) -> NotebookTableOutput {
        let total = self.rows.len();
        let rows: Vec<Vec<serde_json::Value>> = self
            .rows
            .iter()
            .take(200)
            .map(|r| {
                r.iter()
                    .map(|v| {
                        v.to_json()
                            .unwrap_or_else(|_| serde_json::Value::String(v.to_str_basic()))
                    })
                    .collect()
            })
            .collect();
        NotebookTableOutput {
            title: self.title.clone(),
            columns: self.columns.clone(),
            rows,
            total_rows: Some(total),
        }
    }

    pub fn format_table(&self) -> String {
        if self.columns.is_empty() {
            return "Empty DataFrame".to_owned();
        }
        let mut widths: Vec<usize> = self.columns.iter().map(|c| c.len()).collect();
        let str_rows: Vec<Vec<String>> = self
            .rows
            .iter()
            .map(|r| {
                r.iter()
                    .enumerate()
                    .map(|(i, v)| {
                        let s = v.to_str_basic();
                        if i < widths.len() && s.len() > widths[i] {
                            widths[i] = s.len().min(48);
                        }
                        s
                    })
                    .collect()
            })
            .collect();

        let header = self
            .columns
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{:width$}", c, width = widths[i]))
            .collect::<Vec<_>>()
            .join(" | ");
        let sep = widths
            .iter()
            .map(|w| "-".repeat(*w))
            .collect::<Vec<_>>()
            .join("-+-");
        let mut lines = vec![header, sep];
        for r in str_rows {
            let line = r
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let w = widths.get(i).copied().unwrap_or(s.len());
                    format!("{s:width$}", width = w)
                })
                .collect::<Vec<_>>()
                .join(" | ");
            lines.push(line);
        }
        lines.join("\n")
    }
}

#[derive(Clone)]
pub(crate) struct SeriesData {
    pub name: Option<String>,
    pub values: Vec<PyValue>,
}

#[derive(Clone)]
pub(crate) struct ChartSpecData {
    pub chart: NotebookChartOutput,
}

#[derive(Clone)]
pub(crate) struct UnifiedReportData {
    pub source_df: DfData,
    pub summary: Option<DfData>,
    pub chart: Option<NotebookChartOutput>,
}

#[derive(Clone)]
pub(crate) struct FeatureImportanceData {
    pub table: DfData,
    pub chart: NotebookChartOutput,
}

#[derive(Clone)]
pub(crate) struct NdArrayData {
    pub shape: Vec<usize>,
    pub data: Vec<f64>,
}

// ==================== Helpers to Extract DfData ====================

pub(crate) fn extract_df_data(val: &PyValue) -> Result<DfData, PyException> {
    match val {
        PyValue::Instance(inst) => {
            let drc = inst.borrow().native_data.clone();
            if let Some(rc) = drc {
                let g = rc.borrow();
                if let Some(df) = g.downcast_ref::<DfData>() {
                    return Ok(df.clone());
                }
                if let Some(spec) = g.downcast_ref::<HanaDfSpec>() {
                    return spec.collect_df_data();
                }
                if let Some(fi) = g.downcast_ref::<FeatureImportanceData>() {
                    return Ok(fi.table.clone());
                }
                if let Some(ur) = g.downcast_ref::<UnifiedReportData>()
                    && let Some(sum) = &ur.summary
                {
                    return Ok(sum.clone());
                }
            }
            Err(PyException::new(
                "TypeError",
                format!("Expected DataFrame, got '{}'", val.type_name()),
            ))
        }
        PyValue::Dict(d) => build_df_from_dict(&d.borrow()),
        PyValue::List(l) => build_df_from_list(&l.borrow(), None),
        _ => Err(PyException::new(
            "TypeError",
            format!("Cannot convert '{}' to DataFrame", val.type_name()),
        )),
    }
}

fn build_df_from_dict(entries: &[(PyValue, PyValue)]) -> Result<DfData, PyException> {
    let mut columns = Vec::new();
    let mut col_vals: Vec<Vec<PyValue>> = Vec::new();
    let mut max_len = 0usize;
    for (k, v) in entries {
        columns.push(k.to_str_basic());
        let vals = match v {
            PyValue::List(l) => l.borrow().clone(),
            PyValue::Tuple(t) => t.clone(),
            PyValue::Instance(inst) => {
                if let Some(rc) = inst.borrow().native_data.clone() {
                    let g = rc.borrow();
                    if let Some(s) = g.downcast_ref::<SeriesData>() {
                        s.values.clone()
                    } else if let Some(arr) = g.downcast_ref::<NdArrayData>() {
                        arr.data.iter().copied().map(PyValue::Float).collect()
                    } else {
                        vec![v.clone()]
                    }
                } else {
                    vec![v.clone()]
                }
            }
            scalar => vec![scalar.clone()],
        };
        if vals.len() > max_len {
            max_len = vals.len();
        }
        col_vals.push(vals);
    }
    let mut rows = Vec::with_capacity(max_len);
    for r in 0..max_len {
        let mut row = Vec::with_capacity(columns.len());
        for cv in &col_vals {
            if cv.len() == 1 && max_len > 1 {
                row.push(cv[0].clone());
            } else {
                row.push(cv.get(r).cloned().unwrap_or(PyValue::None));
            }
        }
        rows.push(row);
    }
    Ok(DfData {
        columns,
        rows,
        title: None,
    })
}

fn build_df_from_list(
    items: &[PyValue],
    explicit_cols: Option<Vec<String>>,
) -> Result<DfData, PyException> {
    if items.is_empty() {
        return Ok(DfData {
            columns: explicit_cols.unwrap_or_default(),
            rows: Vec::new(),
            title: None,
        });
    }
    if matches!(items[0], PyValue::Dict(_)) {
        let mut columns: Vec<String> = explicit_cols.unwrap_or_default();
        if columns.is_empty() {
            for item in items {
                if let PyValue::Dict(d) = item {
                    for (k, _) in d.borrow().iter() {
                        let ks = k.to_str_basic();
                        if !columns.iter().any(|c| c == &ks) {
                            columns.push(ks);
                        }
                    }
                }
            }
        }
        let mut rows = Vec::with_capacity(items.len());
        for item in items {
            if let PyValue::Dict(d) = item {
                let entries = d.borrow();
                let row: Vec<PyValue> = columns
                    .iter()
                    .map(|c| dict_get(&entries, &PyValue::Str(c.clone())).unwrap_or(PyValue::None))
                    .collect();
                rows.push(row);
            }
        }
        return Ok(DfData {
            columns,
            rows,
            title: None,
        });
    }

    // List of lists / tuples
    let mut rows = Vec::with_capacity(items.len());
    let mut width = 0usize;
    for item in items {
        let row = match item {
            PyValue::List(l) => l.borrow().clone(),
            PyValue::Tuple(t) => t.clone(),
            other => vec![other.clone()],
        };
        if row.len() > width {
            width = row.len();
        }
        rows.push(row);
    }
    let columns = explicit_cols.unwrap_or_else(|| (0..width).map(|i| i.to_string()).collect());
    for row in &mut rows {
        while row.len() < columns.len() {
            row.push(PyValue::None);
        }
    }
    Ok(DfData {
        columns,
        rows,
        title: None,
    })
}

// ==================== ChartSpec Builder ====================

pub(crate) fn make_chart_spec_instance(chart: NotebookChartOutput) -> PyValue {
    let cls = PyClass::new("ChartSpec", Vec::new());
    {
        let mut attrs = cls.attrs.borrow_mut();
        attrs.insert(
            "to_dict".to_owned(),
            PyValue::native_fn("ChartSpec.to_dict", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::dict(Vec::new()));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let spec = g.downcast_ref::<ChartSpecData>().unwrap();
                let jv = serde_json::to_value(&spec.chart).unwrap_or_default();
                Ok(PyValue::from_json(&jv))
            }),
        );
        attrs.insert(
            "__str__".to_owned(),
            PyValue::native_fn("ChartSpec.__str__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Str("ChartSpec()".to_owned()));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let spec = g.downcast_ref::<ChartSpecData>().unwrap();
                let items: Vec<String> = spec
                    .chart
                    .series
                    .iter()
                    .map(|s| format!("{}={:.3}", s.label, s.value))
                    .collect();
                Ok(PyValue::Str(format!(
                    "Chart[{}] {}: {}",
                    spec.chart.kind,
                    spec.chart.title,
                    items.join(", ")
                )))
            }),
        );
        let str_fn = attrs.get("__str__").cloned().unwrap();
        attrs.insert("__repr__".to_owned(), str_fn);
    }

    let title_py = PyValue::Str(chart.title.clone());
    let kind_py = PyValue::Str(chart.kind.clone());
    let series_py = PyValue::list(
        chart
            .series
            .iter()
            .map(|s| {
                PyValue::dict(vec![
                    (
                        PyValue::Str("label".to_owned()),
                        PyValue::Str(s.label.clone()),
                    ),
                    (PyValue::Str("value".to_owned()), PyValue::Float(s.value)),
                ])
            })
            .collect(),
    );

    let inst = PyInstance::with_native(cls, Rc::new(RefCell::new(ChartSpecData { chart })));
    if let PyValue::Instance(i) = &inst {
        let mut b = i.borrow_mut();
        b.attrs.insert("title".to_owned(), title_py);
        b.attrs.insert("kind".to_owned(), kind_py);
        b.attrs.insert("series".to_owned(), series_py);
    }
    inst
}

pub(crate) fn builtin_plot(
    vm: &mut Vm<'_>,
    kind: &str,
    args: Vec<PyValue>,
    kwargs: BTreeMap<String, PyValue>,
) -> Result<PyValue, PyException> {
    let title = args
        .first()
        .or_else(|| kwargs.get("title"))
        .map(|v| v.to_str_basic())
        .unwrap_or_else(|| "Chart".to_owned());
    let labels_val = args
        .get(1)
        .or_else(|| kwargs.get("labels"))
        .ok_or_else(|| PyException::new("TypeError", "plot requires 'labels' argument"))?;
    let values_val = args
        .get(2)
        .or_else(|| kwargs.get("values"))
        .ok_or_else(|| PyException::new("TypeError", "plot requires 'values' argument"))?;
    let labels = vm.to_iterable_vec(labels_val)?;
    let values = vm.to_iterable_vec(values_val)?;
    let series: Vec<NotebookChartSeries> = labels
        .into_iter()
        .zip(values)
        .map(|(l, v)| NotebookChartSeries {
            label: l.to_str_basic(),
            value: v.as_float().unwrap_or(0.0),
        })
        .collect();
    let chart = NotebookChartOutput {
        title,
        kind: kind.to_owned(),
        x_label: kwargs.get("x_label").map(|v| v.to_str_basic()),
        y_label: kwargs.get("y_label").map(|v| v.to_str_basic()),
        series,
    };
    vm.pending_charts.push(chart.clone());
    Ok(make_chart_spec_instance(chart))
}

// ==================== Series Class ====================

pub(crate) fn make_series_class() -> Rc<PyClass> {
    let cls = PyClass::new("Series", Vec::new());
    {
        let cls_new = Rc::clone(&cls);
        let cls_cmp_gt = Rc::clone(&cls);
        let cls_cmp_ge = Rc::clone(&cls);
        let cls_cmp_lt = Rc::clone(&cls);
        let cls_cmp_le = Rc::clone(&cls);
        let cls_cmp_eq = Rc::clone(&cls);
        let cls_cmp_ne = Rc::clone(&cls);
        let cls_add = Rc::clone(&cls);
        let cls_sub = Rc::clone(&cls);
        let cls_mul = Rc::clone(&cls);
        let cls_div = Rc::clone(&cls);
        let cls_head = Rc::clone(&cls);
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("Series.__new__", move |vm, args, kwargs| {
                let data_arg = args.get(1).or_else(|| kwargs.get("data"));
                let values = match data_arg {
                    Some(v) => vm.to_iterable_vec(v)?,
                    None => Vec::new(),
                };
                let name = args
                    .get(2)
                    .or_else(|| kwargs.get("name"))
                    .filter(|v| !matches!(v, PyValue::None))
                    .map(|v| v.to_str_basic());
                Ok(make_series_instance(
                    Rc::clone(&cls_new),
                    SeriesData { name, values },
                ))
            }),
        );

        attrs.insert(
            "__len__".to_owned(),
            PyValue::native_fn("Series.__len__", |_, args, _| {
                let data = extract_series_data(&args)?;
                Ok(PyValue::Int(data.values.len() as i64))
            }),
        );

        attrs.insert(
            "__iter__".to_owned(),
            PyValue::native_fn("Series.__iter__", |_, args, _| {
                let data = extract_series_data(&args)?;
                Ok(PyValue::list(data.values))
            }),
        );

        attrs.insert(
            "__getitem__".to_owned(),
            PyValue::native_fn("Series.__getitem__", |_, args, _| {
                let data = extract_series_data(&args)?;
                let idx = args
                    .get(1)
                    .and_then(|v| v.as_int())
                    .ok_or_else(|| PyException::new("TypeError", "Series index must be integer"))?;
                let len = data.values.len() as i64;
                let pos = if idx < 0 { len + idx } else { idx };
                if pos < 0 || pos >= len {
                    return Err(PyException::new("IndexError", "Series index out of range"));
                }
                Ok(data.values[pos as usize].clone())
            }),
        );

        attrs.insert(
            "__str__".to_owned(),
            PyValue::native_fn("Series.__str__", |_, args, _| {
                let data = extract_series_data(&args)?;
                let mut lines: Vec<String> = data
                    .values
                    .iter()
                    .enumerate()
                    .map(|(i, v)| format!("{i}\t{}", v.to_str_basic()))
                    .collect();
                if let Some(n) = &data.name {
                    lines.push(format!("Name: {n}, Length: {}", data.values.len()));
                }
                Ok(PyValue::Str(lines.join("\n")))
            }),
        );
        let str_fn = attrs.get("__str__").cloned().unwrap();
        attrs.insert("__repr__".to_owned(), str_fn);

        attrs.insert(
            "tolist".to_owned(),
            PyValue::native_fn("Series.tolist", |_, args, _| {
                Ok(PyValue::list(extract_series_data(&args)?.values))
            }),
        );
        attrs.insert(
            "mean".to_owned(),
            PyValue::native_fn("Series.mean", |_, args, _| {
                let nums = series_floats(&extract_series_data(&args)?.values);
                if nums.is_empty() {
                    Ok(PyValue::Float(0.0))
                } else {
                    Ok(PyValue::Float(nums.iter().sum::<f64>() / nums.len() as f64))
                }
            }),
        );
        attrs.insert(
            "sum".to_owned(),
            PyValue::native_fn("Series.sum", |_, args, _| {
                let nums = series_floats(&extract_series_data(&args)?.values);
                Ok(PyValue::Float(nums.iter().sum::<f64>()))
            }),
        );
        attrs.insert(
            "min".to_owned(),
            PyValue::native_fn("Series.min", |_, args, _| {
                let vals = extract_series_data(&args)?.values;
                let mut best: Option<PyValue> = None;
                for v in vals {
                    if matches!(v, PyValue::None) {
                        continue;
                    }
                    best = match best {
                        None => Some(v),
                        Some(cur) => {
                            if v.py_cmp(&cur).unwrap_or(Ordering::Equal) == Ordering::Less {
                                Some(v)
                            } else {
                                Some(cur)
                            }
                        }
                    };
                }
                Ok(best.unwrap_or(PyValue::None))
            }),
        );
        attrs.insert(
            "max".to_owned(),
            PyValue::native_fn("Series.max", |_, args, _| {
                let vals = extract_series_data(&args)?.values;
                let mut best: Option<PyValue> = None;
                for v in vals {
                    if matches!(v, PyValue::None) {
                        continue;
                    }
                    best = match best {
                        None => Some(v),
                        Some(cur) => {
                            if v.py_cmp(&cur).unwrap_or(Ordering::Equal) == Ordering::Greater {
                                Some(v)
                            } else {
                                Some(cur)
                            }
                        }
                    };
                }
                Ok(best.unwrap_or(PyValue::None))
            }),
        );
        attrs.insert(
            "std".to_owned(),
            PyValue::native_fn("Series.std", |_, args, _| {
                let nums = series_floats(&extract_series_data(&args)?.values);
                Ok(PyValue::Float(compute_std(&nums, false)))
            }),
        );
        attrs.insert(
            "count".to_owned(),
            PyValue::native_fn("Series.count", |_, args, _| {
                let c = extract_series_data(&args)?
                    .values
                    .iter()
                    .filter(|v| !matches!(v, PyValue::None))
                    .count();
                Ok(PyValue::Int(c as i64))
            }),
        );
        attrs.insert(
            "unique".to_owned(),
            PyValue::native_fn("Series.unique", |_, args, _| {
                let mut uniq = Vec::new();
                for v in extract_series_data(&args)?.values {
                    if !uniq.iter().any(|u: &PyValue| u.py_eq(&v)) {
                        uniq.push(v);
                    }
                }
                Ok(PyValue::list(uniq))
            }),
        );
        attrs.insert(
            "value_counts".to_owned(),
            PyValue::native_fn("Series.value_counts", |_, args, _| {
                let mut counts: Vec<(PyValue, i64)> = Vec::new();
                for v in extract_series_data(&args)?.values {
                    if matches!(v, PyValue::None) {
                        continue;
                    }
                    if let Some((_, c)) = counts.iter_mut().find(|(k, _)| k.py_eq(&v)) {
                        *c += 1;
                    } else {
                        counts.push((v, 1));
                    }
                }
                counts.sort_by_key(|a| std::cmp::Reverse(a.1));
                Ok(PyValue::dict(
                    counts
                        .into_iter()
                        .map(|(k, c)| (k, PyValue::Int(c)))
                        .collect(),
                ))
            }),
        );
        attrs.insert(
            "head".to_owned(),
            PyValue::native_fn("Series.head", move |_, args, _| {
                let data = extract_series_data(&args)?;
                let n = args.get(1).and_then(|v| v.as_int()).unwrap_or(5).max(0) as usize;
                Ok(make_series_instance(
                    Rc::clone(&cls_head),
                    SeriesData {
                        name: data.name,
                        values: data.values.into_iter().take(n).collect(),
                    },
                ))
            }),
        );

        // Element-wise comparisons returning boolean Series (for df[df['col'] > 10])
        attrs.insert(
            "__gt__".to_owned(),
            PyValue::native_fn("Series.__gt__", move |_, args, _| {
                series_cmp(Rc::clone(&cls_cmp_gt), &args, |a, b| {
                    a.py_cmp(b).is_ok_and(|o| o == Ordering::Greater)
                })
            }),
        );
        attrs.insert(
            "__ge__".to_owned(),
            PyValue::native_fn("Series.__ge__", move |_, args, _| {
                series_cmp(Rc::clone(&cls_cmp_ge), &args, |a, b| {
                    a.py_cmp(b).is_ok_and(|o| o != Ordering::Less)
                })
            }),
        );
        attrs.insert(
            "__lt__".to_owned(),
            PyValue::native_fn("Series.__lt__", move |_, args, _| {
                series_cmp(Rc::clone(&cls_cmp_lt), &args, |a, b| {
                    a.py_cmp(b).is_ok_and(|o| o == Ordering::Less)
                })
            }),
        );
        attrs.insert(
            "__le__".to_owned(),
            PyValue::native_fn("Series.__le__", move |_, args, _| {
                series_cmp(Rc::clone(&cls_cmp_le), &args, |a, b| {
                    a.py_cmp(b).is_ok_and(|o| o != Ordering::Greater)
                })
            }),
        );
        attrs.insert(
            "__eq__".to_owned(),
            PyValue::native_fn("Series.__eq__", move |_, args, _| {
                series_cmp(Rc::clone(&cls_cmp_eq), &args, |a, b| a.py_eq(b))
            }),
        );
        attrs.insert(
            "__ne__".to_owned(),
            PyValue::native_fn("Series.__ne__", move |_, args, _| {
                series_cmp(Rc::clone(&cls_cmp_ne), &args, |a, b| !a.py_eq(b))
            }),
        );

        // Element-wise numeric arithmetic
        attrs.insert(
            "__add__".to_owned(),
            PyValue::native_fn("Series.__add__", move |_, args, _| {
                series_arith(Rc::clone(&cls_add), &args, |a, b| a + b)
            }),
        );
        attrs.insert(
            "__sub__".to_owned(),
            PyValue::native_fn("Series.__sub__", move |_, args, _| {
                series_arith(Rc::clone(&cls_sub), &args, |a, b| a - b)
            }),
        );
        attrs.insert(
            "__mul__".to_owned(),
            PyValue::native_fn("Series.__mul__", move |_, args, _| {
                series_arith(Rc::clone(&cls_mul), &args, |a, b| a * b)
            }),
        );
        attrs.insert(
            "__truediv__".to_owned(),
            PyValue::native_fn("Series.__truediv__", move |_, args, _| {
                series_arith(Rc::clone(&cls_div), &args, |a, b| {
                    if b == 0.0 { 0.0 } else { a / b }
                })
            }),
        );
    }
    cls
}

pub(crate) fn make_series_instance(cls: Rc<PyClass>, data: SeriesData) -> PyValue {
    let name_py = data
        .name
        .as_ref()
        .map(|s| PyValue::Str(s.clone()))
        .unwrap_or(PyValue::None);
    let values_py = PyValue::list(data.values.clone());
    let inst = PyInstance::with_native(cls, Rc::new(RefCell::new(data)));
    if let PyValue::Instance(i) = &inst {
        let mut b = i.borrow_mut();
        b.attrs.insert("name".to_owned(), name_py);
        b.attrs.insert("values".to_owned(), values_py);
    }
    inst
}

fn extract_series_data(args: &[PyValue]) -> Result<SeriesData, PyException> {
    let Some(PyValue::Instance(i)) = args.first() else {
        return Err(PyException::new("TypeError", "expected Series"));
    };
    let drc = i.borrow().native_data.clone().unwrap();
    let g = drc.borrow();
    g.downcast_ref::<SeriesData>()
        .cloned()
        .ok_or_else(|| PyException::new("RuntimeError", "Invalid Series state"))
}

fn series_cmp(
    cls: Rc<PyClass>,
    args: &[PyValue],
    pred: impl Fn(&PyValue, &PyValue) -> bool,
) -> Result<PyValue, PyException> {
    let data = extract_series_data(args)?;
    let rhs = args.get(1).cloned().unwrap_or(PyValue::None);
    let out: Vec<PyValue> = data
        .values
        .iter()
        .map(|v| PyValue::Bool(pred(v, &rhs)))
        .collect();
    Ok(make_series_instance(
        cls,
        SeriesData {
            name: data.name,
            values: out,
        },
    ))
}

fn series_arith(
    cls: Rc<PyClass>,
    args: &[PyValue],
    op: impl Fn(f64, f64) -> f64,
) -> Result<PyValue, PyException> {
    let data = extract_series_data(args)?;
    let rhs = args.get(1).cloned().unwrap_or(PyValue::Float(0.0));
    let out: Vec<PyValue> = match &rhs {
        PyValue::Instance(ri) => {
            if let Some(rc) = ri.borrow().native_data.clone()
                && let Some(other) = rc.borrow().downcast_ref::<SeriesData>()
            {
                data.values
                    .iter()
                    .zip(other.values.iter())
                    .map(|(a, b)| match (a.as_float(), b.as_float()) {
                        (Some(fa), Some(fb)) => PyValue::Float(op(fa, fb)),
                        _ => PyValue::None,
                    })
                    .collect()
            } else {
                return Err(PyException::new("TypeError", "Unsupported Series operand"));
            }
        }
        scalar => {
            let fb = scalar
                .as_float()
                .ok_or_else(|| PyException::new("TypeError", "Series arithmetic expects number"))?;
            data.values
                .iter()
                .map(|a| match a.as_float() {
                    Some(fa) => PyValue::Float(op(fa, fb)),
                    None => PyValue::None,
                })
                .collect()
        }
    };
    Ok(make_series_instance(
        cls,
        SeriesData {
            name: data.name,
            values: out,
        },
    ))
}

fn series_floats(vals: &[PyValue]) -> Vec<f64> {
    vals.iter().filter_map(PyValue::as_float).collect()
}

fn compute_std(nums: &[f64], population: bool) -> f64 {
    if nums.is_empty() || (!population && nums.len() < 2) {
        return 0.0;
    }
    let mean = nums.iter().sum::<f64>() / nums.len() as f64;
    let denom = if population {
        nums.len() as f64
    } else {
        (nums.len() - 1) as f64
    };
    let var = nums.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / denom;
    var.sqrt()
}

// ==================== Unified PandasDataFrame Class ====================

struct GroupByData {
    by_col: String,
    df: DfData,
}

pub(crate) fn make_dataframe_class() -> Rc<PyClass> {
    let series_cls = make_series_class();
    let cls = PyClass::new("PandasDataFrame", Vec::new());
    {
        let cls_new = Rc::clone(&cls);
        let cls_head = Rc::clone(&cls);
        let cls_tail = Rc::clone(&cls);
        let cls_getitem = Rc::clone(&cls);
        let cls_describe = Rc::clone(&cls);
        let cls_sort = Rc::clone(&cls);
        let cls_groupby = Rc::clone(&cls);
        let cls_copy = Rc::clone(&cls);
        let series_getitem = Rc::clone(&series_cls);
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("DataFrame.__new__", move |vm, args, kwargs| {
                let explicit_cols = kwargs
                    .get("columns")
                    .or_else(|| args.get(2))
                    .filter(|v| !matches!(v, PyValue::None))
                    .map(|v| {
                        vm.to_iterable_vec(v)
                            .map(|items| items.into_iter().map(|x| x.to_str_basic()).collect())
                    })
                    .transpose()?;
                let data_arg = args.get(1).or_else(|| kwargs.get("data"));
                let df = match data_arg {
                    None | Some(PyValue::None) => DfData {
                        columns: explicit_cols.unwrap_or_default(),
                        rows: Vec::new(),
                        title: None,
                    },
                    Some(PyValue::Dict(d)) => {
                        let mut df = build_df_from_dict(&d.borrow())?;
                        if let Some(cols) = explicit_cols {
                            df.columns = cols;
                        }
                        df
                    }
                    Some(PyValue::List(l)) => build_df_from_list(&l.borrow(), explicit_cols)?,
                    Some(other) => extract_df_data(other)?,
                };
                Ok(make_dataframe_instance(Rc::clone(&cls_new), df))
            }),
        );

        attrs.insert(
            "__len__".to_owned(),
            PyValue::native_fn("DataFrame.__len__", |_, args, _| {
                let data = extract_df_data(args.first().unwrap_or(&PyValue::None))?;
                Ok(PyValue::Int(data.rows.len() as i64))
            }),
        );

        attrs.insert(
            "__str__".to_owned(),
            PyValue::native_fn("DataFrame.__str__", |_, args, _| {
                let data = extract_df_data(args.first().unwrap_or(&PyValue::None))?;
                Ok(PyValue::Str(data.format_table()))
            }),
        );

        attrs.insert(
            "__repr__".to_owned(),
            PyValue::native_fn("DataFrame.__repr__", |_, args, _| {
                let data = extract_df_data(args.first().unwrap_or(&PyValue::None))?;
                Ok(PyValue::Str(data.format_table()))
            }),
        );

        attrs.insert(
            "__getitem__".to_owned(),
            PyValue::native_fn("DataFrame.__getitem__", move |_, args, _| {
                let (Some(df_val), Some(idx)) = (args.first(), args.get(1)) else {
                    return Err(PyException::new("TypeError", "DataFrame.__getitem__"));
                };
                let data = extract_df_data(df_val)?;
                match idx {
                    PyValue::Str(col_name) => {
                        let col_idx = data
                            .col_index(col_name)
                            .ok_or_else(|| PyException::new("KeyError", format!("'{col_name}'")))?;
                        let vals: Vec<PyValue> = data
                            .rows
                            .iter()
                            .map(|r| r.get(col_idx).cloned().unwrap_or(PyValue::None))
                            .collect();
                        Ok(make_series_instance(
                            Rc::clone(&series_getitem),
                            SeriesData {
                                name: Some(data.columns[col_idx].clone()),
                                values: vals,
                            },
                        ))
                    }
                    PyValue::Instance(mask_inst) => {
                        if let Some(rc) = mask_inst.borrow().native_data.clone()
                            && let Some(s) = rc.borrow().downcast_ref::<SeriesData>()
                        {
                            let filtered: Vec<Vec<PyValue>> = data
                                .rows
                                .into_iter()
                                .zip(s.values.iter())
                                .filter(|(_, flag)| flag.is_truthy())
                                .map(|(r, _)| r)
                                .collect();
                            return Ok(make_dataframe_instance(
                                Rc::clone(&cls_getitem),
                                DfData {
                                    columns: data.columns,
                                    rows: filtered,
                                    title: data.title,
                                },
                            ));
                        }
                        Err(PyException::new(
                            "TypeError",
                            "Unsupported DataFrame index object",
                        ))
                    }
                    PyValue::List(lst) => {
                        let items = lst.borrow();
                        if items.is_empty() {
                            return Ok(make_dataframe_instance(
                                Rc::clone(&cls_getitem),
                                DfData {
                                    columns: Vec::new(),
                                    rows: Vec::new(),
                                    title: data.title,
                                },
                            ));
                        }
                        if items.iter().all(|v| matches!(v, PyValue::Bool(_)))
                            && items.len() == data.rows.len()
                        {
                            let filtered: Vec<Vec<PyValue>> = data
                                .rows
                                .into_iter()
                                .zip(items.iter())
                                .filter(|(_, flag)| flag.is_truthy())
                                .map(|(r, _)| r)
                                .collect();
                            return Ok(make_dataframe_instance(
                                Rc::clone(&cls_getitem),
                                DfData {
                                    columns: data.columns,
                                    rows: filtered,
                                    title: data.title,
                                },
                            ));
                        }
                        let mut col_indices = Vec::new();
                        let mut new_cols = Vec::new();
                        for col_v in items.iter() {
                            let cname = col_v.to_str_basic();
                            let ci = data.col_index(&cname).ok_or_else(|| {
                                PyException::new("KeyError", format!("'{cname}'"))
                            })?;
                            col_indices.push(ci);
                            new_cols.push(data.columns[ci].clone());
                        }
                        let new_rows: Vec<Vec<PyValue>> = data
                            .rows
                            .iter()
                            .map(|r| {
                                col_indices
                                    .iter()
                                    .map(|&ci| r.get(ci).cloned().unwrap_or(PyValue::None))
                                    .collect()
                            })
                            .collect();
                        Ok(make_dataframe_instance(
                            Rc::clone(&cls_getitem),
                            DfData {
                                columns: new_cols,
                                rows: new_rows,
                                title: data.title,
                            },
                        ))
                    }
                    PyValue::Tuple(tup) => {
                        // Support df[row_idx, col_name] or df[col_a, col_b]
                        if tup.len() == 2
                            && let Some(row_i) = tup[0].as_int()
                            && let PyValue::Str(col_name) = &tup[1]
                        {
                            let len = data.rows.len() as i64;
                            let pos = if row_i < 0 { len + row_i } else { row_i };
                            if pos < 0 || pos >= len {
                                return Err(PyException::new(
                                    "IndexError",
                                    "DataFrame row index out of range",
                                ));
                            }
                            let ci = data.col_index(col_name).ok_or_else(|| {
                                PyException::new("KeyError", format!("'{col_name}'"))
                            })?;
                            return Ok(data.rows[pos as usize]
                                .get(ci)
                                .cloned()
                                .unwrap_or(PyValue::None));
                        }
                        let mut col_indices = Vec::new();
                        let mut new_cols = Vec::new();
                        for col_v in tup {
                            let cname = col_v.to_str_basic();
                            let ci = data.col_index(&cname).ok_or_else(|| {
                                PyException::new("KeyError", format!("'{cname}'"))
                            })?;
                            col_indices.push(ci);
                            new_cols.push(data.columns[ci].clone());
                        }
                        let new_rows: Vec<Vec<PyValue>> = data
                            .rows
                            .iter()
                            .map(|r| {
                                col_indices
                                    .iter()
                                    .map(|&ci| r.get(ci).cloned().unwrap_or(PyValue::None))
                                    .collect()
                            })
                            .collect();
                        Ok(make_dataframe_instance(
                            Rc::clone(&cls_getitem),
                            DfData {
                                columns: new_cols,
                                rows: new_rows,
                                title: data.title,
                            },
                        ))
                    }
                    other => {
                        let n = other.as_int().ok_or_else(|| {
                            PyException::new(
                                "TypeError",
                                "DataFrame index must be int, str, or mask",
                            )
                        })?;
                        let len = data.rows.len() as i64;
                        let pos = if n < 0 { len + n } else { n };
                        if pos < 0 || pos >= len {
                            return Err(PyException::new(
                                "IndexError",
                                "DataFrame row index out of range",
                            ));
                        }
                        Ok(data.row_to_dict(pos as usize))
                    }
                }
            }),
        );

        attrs.insert(
            "__setitem__".to_owned(),
            PyValue::native_fn("DataFrame.__setitem__", |vm, args, _| {
                let (Some(PyValue::Instance(inst)), Some(col_v), Some(val)) =
                    (args.first(), args.get(1), args.get(2))
                else {
                    return Err(PyException::new("TypeError", "DataFrame.__setitem__"));
                };
                let col_name = col_v.to_str_basic();
                let new_vals = match val {
                    PyValue::List(_) | PyValue::Tuple(_) | PyValue::Instance(_) => {
                        vm.to_iterable_vec(val)?
                    }
                    scalar => vec![scalar.clone()],
                };
                let drc = inst.borrow().native_data.clone().unwrap();
                let mut g = drc.borrow_mut();
                let data = g.downcast_mut::<DfData>().unwrap();
                let existing_idx = data.col_index(&col_name);
                let col_idx = match existing_idx {
                    Some(i) => i,
                    None => {
                        data.columns.push(col_name);
                        for r in &mut data.rows {
                            r.push(PyValue::None);
                        }
                        data.columns.len() - 1
                    }
                };
                for (ri, row) in data.rows.iter_mut().enumerate() {
                    let v = if new_vals.len() == 1 {
                        new_vals[0].clone()
                    } else {
                        new_vals.get(ri).cloned().unwrap_or(PyValue::None)
                    };
                    if col_idx < row.len() {
                        row[col_idx] = v;
                    }
                }
                let cols_py =
                    PyValue::list(data.columns.iter().cloned().map(PyValue::Str).collect());
                let shape_py = PyValue::Tuple(vec![
                    PyValue::Int(data.rows.len() as i64),
                    PyValue::Int(data.columns.len() as i64),
                ]);
                drop(g);
                let mut ib = inst.borrow_mut();
                ib.attrs.insert("columns".to_owned(), cols_py);
                ib.attrs.insert("shape".to_owned(), shape_py);
                Ok(PyValue::None)
            }),
        );

        attrs.insert(
            "__iter__".to_owned(),
            PyValue::native_fn("DataFrame.__iter__", |_, args, _| {
                let data = extract_df_data(args.first().unwrap_or(&PyValue::None))?;
                let rows: Vec<PyValue> =
                    (0..data.rows.len()).map(|r| data.row_to_dict(r)).collect();
                Ok(PyValue::list(rows))
            }),
        );

        attrs.insert(
            "to_dict".to_owned(),
            PyValue::native_fn("DataFrame.to_dict", |_, args, kwargs| {
                let data = extract_df_data(args.first().unwrap_or(&PyValue::None))?;
                let orient = args
                    .get(1)
                    .or_else(|| kwargs.get("orient"))
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "records".to_owned());
                if orient == "list" {
                    let mut entries = Vec::new();
                    for (ci, col) in data.columns.iter().enumerate() {
                        let vals: Vec<PyValue> = data
                            .rows
                            .iter()
                            .map(|r| r.get(ci).cloned().unwrap_or(PyValue::None))
                            .collect();
                        entries.push((PyValue::Str(col.clone()), PyValue::list(vals)));
                    }
                    Ok(PyValue::dict(entries))
                } else if orient == "dict" {
                    let mut entries = Vec::new();
                    for (ci, col) in data.columns.iter().enumerate() {
                        let row_map: Vec<(PyValue, PyValue)> = data
                            .rows
                            .iter()
                            .enumerate()
                            .map(|(ri, r)| {
                                (
                                    PyValue::Int(ri as i64),
                                    r.get(ci).cloned().unwrap_or(PyValue::None),
                                )
                            })
                            .collect();
                        entries.push((PyValue::Str(col.clone()), PyValue::dict(row_map)));
                    }
                    Ok(PyValue::dict(entries))
                } else {
                    let rows: Vec<PyValue> =
                        (0..data.rows.len()).map(|r| data.row_to_dict(r)).collect();
                    Ok(PyValue::list(rows))
                }
            }),
        );

        attrs.insert(
            "head".to_owned(),
            PyValue::native_fn("DataFrame.head", move |_, args, _| {
                let data = extract_df_data(args.first().unwrap_or(&PyValue::None))?;
                let n = args.get(1).and_then(|v| v.as_int()).unwrap_or(5).max(0) as usize;
                Ok(make_dataframe_instance(
                    Rc::clone(&cls_head),
                    DfData {
                        columns: data.columns,
                        rows: data.rows.into_iter().take(n).collect(),
                        title: data.title,
                    },
                ))
            }),
        );

        attrs.insert(
            "tail".to_owned(),
            PyValue::native_fn("DataFrame.tail", move |_, args, _| {
                let data = extract_df_data(args.first().unwrap_or(&PyValue::None))?;
                let n = args.get(1).and_then(|v| v.as_int()).unwrap_or(5).max(0) as usize;
                let skip = data.rows.len().saturating_sub(n);
                Ok(make_dataframe_instance(
                    Rc::clone(&cls_tail),
                    DfData {
                        columns: data.columns,
                        rows: data.rows.into_iter().skip(skip).collect(),
                        title: data.title,
                    },
                ))
            }),
        );

        attrs.insert(
            "describe".to_owned(),
            PyValue::native_fn("DataFrame.describe", move |_, args, _| {
                let data = extract_df_data(args.first().unwrap_or(&PyValue::None))?;
                let mut num_cols: Vec<(String, Vec<f64>)> = Vec::new();
                for (ci, col) in data.columns.iter().enumerate() {
                    let vals: Vec<f64> = data
                        .rows
                        .iter()
                        .filter_map(|r| r.get(ci).and_then(PyValue::as_float))
                        .collect();
                    if !vals.is_empty() {
                        num_cols.push((col.clone(), vals));
                    }
                }
                let mut columns = vec!["stat".to_owned()];
                for (c, _) in &num_cols {
                    columns.push(c.clone());
                }
                let stat_names = ["count", "mean", "std", "min", "50%", "max"];
                let mut rows = Vec::new();
                for stat in stat_names {
                    let mut row = vec![PyValue::Str(stat.to_owned())];
                    for (_, vals) in &num_cols {
                        let mut sorted = vals.clone();
                        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
                        let v = match stat {
                            "count" => vals.len() as f64,
                            "mean" => vals.iter().sum::<f64>() / vals.len() as f64,
                            "std" => compute_std(vals, false),
                            "min" => sorted[0],
                            "50%" => {
                                let mid = sorted.len() / 2;
                                if sorted.len() % 2 == 1 {
                                    sorted[mid]
                                } else {
                                    (sorted[mid - 1] + sorted[mid]) / 2.0
                                }
                            }
                            "max" => sorted[sorted.len() - 1],
                            _ => 0.0,
                        };
                        row.push(PyValue::Float((v * 10_000.0).round() / 10_000.0));
                    }
                    rows.push(row);
                }
                Ok(make_dataframe_instance(
                    Rc::clone(&cls_describe),
                    DfData {
                        columns,
                        rows,
                        title: Some("DataFrame.describe()".to_owned()),
                    },
                ))
            }),
        );

        attrs.insert(
            "sort_values".to_owned(),
            PyValue::native_fn("DataFrame.sort_values", move |_, args, kwargs| {
                let mut data = extract_df_data(args.first().unwrap_or(&PyValue::None))?;
                let by = args
                    .get(1)
                    .or_else(|| kwargs.get("by"))
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| {
                        PyException::new("TypeError", "sort_values() requires 'by' column")
                    })?;
                let ascending = args
                    .get(2)
                    .or_else(|| kwargs.get("ascending"))
                    .map(|v| v.is_truthy())
                    .unwrap_or(true);
                let col_idx = data
                    .col_index(&by)
                    .ok_or_else(|| PyException::new("KeyError", format!("'{by}'")))?;
                data.rows.sort_by(|a, b| {
                    let va = a.get(col_idx).unwrap_or(&PyValue::None);
                    let vb = b.get(col_idx).unwrap_or(&PyValue::None);
                    let ord = va.py_cmp(vb).unwrap_or(Ordering::Equal);
                    if ascending { ord } else { ord.reverse() }
                });
                Ok(make_dataframe_instance(Rc::clone(&cls_sort), data))
            }),
        );

        attrs.insert(
            "groupby".to_owned(),
            PyValue::native_fn("DataFrame.groupby", move |_, args, kwargs| {
                let df = extract_df_data(args.first().unwrap_or(&PyValue::None))?;
                let by_col = args
                    .get(1)
                    .or_else(|| kwargs.get("by"))
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| {
                        PyException::new("TypeError", "groupby() requires 'by' column")
                    })?;
                if df.col_index(&by_col).is_none() {
                    return Err(PyException::new("KeyError", format!("'{by_col}'")));
                }
                Ok(make_groupby_instance(
                    Rc::clone(&cls_groupby),
                    GroupByData { by_col, df },
                ))
            }),
        );

        attrs.insert(
            "collect".to_owned(),
            PyValue::native_fn("DataFrame.collect", |_, args, _| {
                Ok(args.into_iter().next().unwrap_or(PyValue::None))
            }),
        );

        attrs.insert(
            "count".to_owned(),
            PyValue::native_fn("DataFrame.count", |_, args, _| {
                let data = extract_df_data(args.first().unwrap_or(&PyValue::None))?;
                Ok(PyValue::Int(data.rows.len() as i64))
            }),
        );

        attrs.insert(
            "copy".to_owned(),
            PyValue::native_fn("DataFrame.copy", move |_, args, _| {
                let data = extract_df_data(args.first().unwrap_or(&PyValue::None))?;
                Ok(make_dataframe_instance(Rc::clone(&cls_copy), data))
            }),
        );
    }
    cls
}

pub(crate) fn make_dataframe_instance(cls: Rc<PyClass>, data: DfData) -> PyValue {
    let cols_py = PyValue::list(data.columns.iter().cloned().map(PyValue::Str).collect());
    let shape_py = PyValue::Tuple(vec![
        PyValue::Int(data.rows.len() as i64),
        PyValue::Int(data.columns.len() as i64),
    ]);
    let inst = PyInstance::with_native(cls, Rc::new(RefCell::new(data)));
    if let PyValue::Instance(i) = &inst {
        i.borrow_mut().attrs.insert("columns".to_owned(), cols_py);
        i.borrow_mut().attrs.insert("shape".to_owned(), shape_py);
    }
    inst
}

fn make_groupby_instance(df_cls: Rc<PyClass>, gb: GroupByData) -> PyValue {
    let cls = PyClass::new("DataFrameGroupBy", Vec::new());
    {
        let mut attrs = cls.attrs.borrow_mut();
        for agg in ["mean", "sum", "count", "min", "max"] {
            let agg_name = agg.to_owned();
            let df_c = Rc::clone(&df_cls);
            attrs.insert(
                agg.to_owned(),
                PyValue::native_fn(format!("DataFrameGroupBy.{agg}"), move |_, args, _| {
                    let Some(PyValue::Instance(inst)) = args.first() else {
                        return Err(PyException::new("TypeError", "expected GroupBy"));
                    };
                    let drc = inst.borrow().native_data.clone().unwrap();
                    let g = drc.borrow();
                    let data = g.downcast_ref::<GroupByData>().unwrap();
                    let out = run_groupby_agg(&data.df, &data.by_col, &agg_name)?;
                    Ok(make_dataframe_instance(Rc::clone(&df_c), out))
                }),
            );
        }
    }
    PyInstance::with_native(cls, Rc::new(RefCell::new(gb)))
}

fn run_groupby_agg(df: &DfData, by_col: &str, agg: &str) -> Result<DfData, PyException> {
    let by_idx = df
        .col_index(by_col)
        .ok_or_else(|| PyException::new("KeyError", format!("'{by_col}'")))?;
    let mut groups: Vec<(PyValue, Vec<usize>)> = Vec::new();
    for (ri, row) in df.rows.iter().enumerate() {
        let key = row.get(by_idx).cloned().unwrap_or(PyValue::None);
        if let Some((_, idxs)) = groups.iter_mut().find(|(k, _)| k.py_eq(&key)) {
            idxs.push(ri);
        } else {
            groups.push((key, vec![ri]));
        }
    }

    let mut out_cols = vec![df.columns[by_idx].clone()];
    let mut target_indices = Vec::new();
    for (ci, col) in df.columns.iter().enumerate() {
        if ci == by_idx {
            continue;
        }
        let is_numeric = df
            .rows
            .iter()
            .any(|r| r.get(ci).and_then(PyValue::as_float).is_some());
        if agg == "count" || is_numeric {
            out_cols.push(col.clone());
            target_indices.push(ci);
        }
    }

    let mut out_rows = Vec::with_capacity(groups.len());
    for (key, idxs) in groups {
        let mut row = vec![key];
        for &ci in &target_indices {
            if agg == "count" {
                let c = idxs
                    .iter()
                    .filter(|&&ri| !matches!(df.rows[ri].get(ci), None | Some(PyValue::None)))
                    .count();
                row.push(PyValue::Int(c as i64));
                continue;
            }
            let nums: Vec<f64> = idxs
                .iter()
                .filter_map(|&ri| df.rows[ri].get(ci).and_then(PyValue::as_float))
                .collect();
            if nums.is_empty() {
                row.push(PyValue::None);
            } else {
                let val = match agg {
                    "mean" => nums.iter().sum::<f64>() / nums.len() as f64,
                    "sum" => nums.iter().sum::<f64>(),
                    "min" => nums.iter().copied().fold(f64::INFINITY, f64::min),
                    "max" => nums.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                    _ => 0.0,
                };
                row.push(PyValue::Float((val * 10_000.0).round() / 10_000.0));
            }
        }
        out_rows.push(row);
    }

    Ok(DfData {
        columns: out_cols,
        rows: out_rows,
        title: Some(format!("groupby({by_col}).{agg}()")),
    })
}

pub(crate) fn build_pandas_module() -> PyValue {
    let df_cls = make_dataframe_class();
    let series_cls = make_series_class();
    let m = PyModule::new("pandas");
    {
        let mut attrs = m.borrow_mut();
        attrs
            .attrs
            .insert("DataFrame".to_owned(), PyValue::Class(df_cls));
        attrs
            .attrs
            .insert("Series".to_owned(), PyValue::Class(series_cls));
    }
    PyValue::Module(m)
}

// ==================== numpy Module ====================

fn extract_1d_or_2d_floats(
    vm: &mut Vm<'_>,
    val: &PyValue,
) -> Result<(Vec<usize>, Vec<f64>), PyException> {
    if let PyValue::Instance(inst) = val
        && let Some(rc) = inst.borrow().native_data.clone()
    {
        let g = rc.borrow();
        if let Some(arr) = g.downcast_ref::<NdArrayData>() {
            return Ok((arr.shape.clone(), arr.data.clone()));
        }
        if let Some(s) = g.downcast_ref::<SeriesData>() {
            let data: Vec<f64> = s
                .values
                .iter()
                .map(|v| v.as_float().unwrap_or(0.0))
                .collect();
            let len = data.len();
            return Ok((vec![len], data));
        }
    }
    let items = vm.to_iterable_vec(val)?;
    if items.is_empty() {
        return Ok((vec![0], Vec::new()));
    }
    if matches!(items[0], PyValue::List(_) | PyValue::Tuple(_)) {
        let mut flat = Vec::new();
        let rows = items.len();
        let mut cols = 0usize;
        for row_v in items {
            let row = vm.to_iterable_vec(&row_v)?;
            if cols == 0 {
                cols = row.len();
            }
            for x in row {
                flat.push(x.as_float().ok_or_else(|| {
                    PyException::new("TypeError", "numpy array elements must be numeric")
                })?);
            }
        }
        Ok((vec![rows, cols], flat))
    } else {
        let mut flat = Vec::with_capacity(items.len());
        for x in items {
            flat.push(x.as_float().ok_or_else(|| {
                PyException::new("TypeError", "numpy array elements must be numeric")
            })?);
        }
        let len = flat.len();
        Ok((vec![len], flat))
    }
}

fn make_ndarray_class() -> Rc<PyClass> {
    let cls = PyClass::new("ndarray", Vec::new());
    {
        let cls_add = Rc::clone(&cls);
        let cls_sub = Rc::clone(&cls);
        let cls_mul = Rc::clone(&cls);
        let cls_div = Rc::clone(&cls);
        let cls_t = Rc::clone(&cls);
        let cls_get = Rc::clone(&cls);
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "__len__".to_owned(),
            PyValue::native_fn("ndarray.__len__", |_, args, _| {
                let arr = extract_ndarray(&args)?;
                Ok(PyValue::Int(arr.shape.first().copied().unwrap_or(0) as i64))
            }),
        );

        attrs.insert(
            "tolist".to_owned(),
            PyValue::native_fn("ndarray.tolist", |_, args, _| {
                let arr = extract_ndarray(&args)?;
                Ok(ndarray_to_py_list(&arr))
            }),
        );

        attrs.insert(
            "__iter__".to_owned(),
            PyValue::native_fn("ndarray.__iter__", |_, args, _| {
                let arr = extract_ndarray(&args)?;
                Ok(ndarray_to_py_list(&arr))
            }),
        );

        attrs.insert(
            "__getitem__".to_owned(),
            PyValue::native_fn("ndarray.__getitem__", move |_, args, _| {
                let arr = extract_ndarray(&args)?;
                if let Some(PyValue::Tuple(tup)) = args.get(1)
                    && tup.len() == 2
                    && arr.shape.len() == 2
                {
                    let r = tup[0].as_int().ok_or_else(|| {
                        PyException::new("TypeError", "ndarray row index must be integer")
                    })?;
                    let c = tup[1].as_int().ok_or_else(|| {
                        PyException::new("TypeError", "ndarray col index must be integer")
                    })?;
                    let rows = arr.shape[0] as i64;
                    let cols = arr.shape[1] as i64;
                    let rp = if r < 0 { rows + r } else { r };
                    let cp = if c < 0 { cols + c } else { c };
                    if rp < 0 || rp >= rows || cp < 0 || cp >= cols {
                        return Err(PyException::new("IndexError", "ndarray index out of range"));
                    }
                    return Ok(PyValue::Float(arr.data[(rp * cols + cp) as usize]));
                }
                let idx = args.get(1).and_then(|v| v.as_int()).ok_or_else(|| {
                    PyException::new("TypeError", "ndarray index must be integer")
                })?;
                if arr.shape.len() == 2 {
                    let rows = arr.shape[0] as i64;
                    let cols = arr.shape[1];
                    let pos = if idx < 0 { rows + idx } else { idx };
                    if pos < 0 || pos >= rows {
                        return Err(PyException::new("IndexError", "ndarray index out of range"));
                    }
                    let start = pos as usize * cols;
                    let slice = arr.data[start..start + cols].to_vec();
                    Ok(make_ndarray_instance(
                        Rc::clone(&cls_get),
                        NdArrayData {
                            shape: vec![cols],
                            data: slice,
                        },
                    ))
                } else {
                    let len = arr.data.len() as i64;
                    let pos = if idx < 0 { len + idx } else { idx };
                    if pos < 0 || pos >= len {
                        return Err(PyException::new("IndexError", "ndarray index out of range"));
                    }
                    Ok(PyValue::Float(arr.data[pos as usize]))
                }
            }),
        );

        attrs.insert(
            "__str__".to_owned(),
            PyValue::native_fn("ndarray.__str__", |_, args, _| {
                let arr = extract_ndarray(&args)?;
                Ok(PyValue::Str(format!(
                    "array({})",
                    ndarray_to_py_list(&arr).to_str_basic()
                )))
            }),
        );
        let str_fn = attrs.get("__str__").cloned().unwrap();
        attrs.insert("__repr__".to_owned(), str_fn);

        attrs.insert(
            "mean".to_owned(),
            PyValue::native_fn("ndarray.mean", |_, args, _| {
                let arr = extract_ndarray(&args)?;
                let v = if arr.data.is_empty() {
                    0.0
                } else {
                    arr.data.iter().sum::<f64>() / arr.data.len() as f64
                };
                Ok(PyValue::Float(v))
            }),
        );
        attrs.insert(
            "std".to_owned(),
            PyValue::native_fn("ndarray.std", |_, args, _| {
                let arr = extract_ndarray(&args)?;
                Ok(PyValue::Float(compute_std(&arr.data, true)))
            }),
        );
        attrs.insert(
            "sum".to_owned(),
            PyValue::native_fn("ndarray.sum", |_, args, _| {
                let arr = extract_ndarray(&args)?;
                Ok(PyValue::Float(arr.data.iter().sum()))
            }),
        );
        attrs.insert(
            "min".to_owned(),
            PyValue::native_fn("ndarray.min", |_, args, _| {
                let arr = extract_ndarray(&args)?;
                let v = arr.data.iter().copied().fold(f64::INFINITY, f64::min);
                Ok(PyValue::Float(if v.is_infinite() { 0.0 } else { v }))
            }),
        );
        attrs.insert(
            "max".to_owned(),
            PyValue::native_fn("ndarray.max", |_, args, _| {
                let arr = extract_ndarray(&args)?;
                let v = arr.data.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                Ok(PyValue::Float(if v.is_infinite() { 0.0 } else { v }))
            }),
        );
        attrs.insert(
            "dot".to_owned(),
            PyValue::native_fn("ndarray.dot", |vm, args, _| {
                let a = extract_ndarray(&args)?;
                let b_val = args
                    .get(1)
                    .ok_or_else(|| PyException::new("TypeError", "dot() requires 1 argument"))?;
                let (b_shape, b_data) = extract_1d_or_2d_floats(vm, b_val)?;
                numpy_dot_impl(&a.shape, &a.data, &b_shape, &b_data)
            }),
        );
        attrs.insert(
            "__prop_T".to_owned(),
            PyValue::native_fn("ndarray.T", move |_, args, _| {
                let arr = extract_ndarray(&args)?;
                if arr.shape.len() == 2 {
                    let (r, c) = (arr.shape[0], arr.shape[1]);
                    let mut transposed = vec![0.0; r * c];
                    for i in 0..r {
                        for j in 0..c {
                            transposed[j * r + i] = arr.data[i * c + j];
                        }
                    }
                    Ok(make_ndarray_instance(
                        Rc::clone(&cls_t),
                        NdArrayData {
                            shape: vec![c, r],
                            data: transposed,
                        },
                    ))
                } else {
                    Ok(make_ndarray_instance(Rc::clone(&cls_t), arr))
                }
            }),
        );

        attrs.insert(
            "__add__".to_owned(),
            PyValue::native_fn("ndarray.__add__", move |vm, args, _| {
                ndarray_arith(vm, Rc::clone(&cls_add), &args, |a, b| a + b)
            }),
        );
        attrs.insert(
            "__sub__".to_owned(),
            PyValue::native_fn("ndarray.__sub__", move |vm, args, _| {
                ndarray_arith(vm, Rc::clone(&cls_sub), &args, |a, b| a - b)
            }),
        );
        attrs.insert(
            "__mul__".to_owned(),
            PyValue::native_fn("ndarray.__mul__", move |vm, args, _| {
                ndarray_arith(vm, Rc::clone(&cls_mul), &args, |a, b| a * b)
            }),
        );
        attrs.insert(
            "__truediv__".to_owned(),
            PyValue::native_fn("ndarray.__truediv__", move |vm, args, _| {
                ndarray_arith(vm, Rc::clone(&cls_div), &args, |a, b| {
                    if b == 0.0 { 0.0 } else { a / b }
                })
            }),
        );
    }
    cls
}

fn make_ndarray_instance(cls: Rc<PyClass>, arr: NdArrayData) -> PyValue {
    let shape_py = PyValue::Tuple(arr.shape.iter().map(|&d| PyValue::Int(d as i64)).collect());
    let ndim_py = PyValue::Int(arr.shape.len() as i64);
    let size_py = PyValue::Int(arr.data.len() as i64);
    let inst = PyInstance::with_native(cls, Rc::new(RefCell::new(arr)));
    if let PyValue::Instance(i) = &inst {
        let mut b = i.borrow_mut();
        b.attrs.insert("shape".to_owned(), shape_py);
        b.attrs.insert("ndim".to_owned(), ndim_py);
        b.attrs.insert("size".to_owned(), size_py);
        b.attrs
            .insert("dtype".to_owned(), PyValue::Str("float64".to_owned()));
    }
    inst
}

fn extract_ndarray(args: &[PyValue]) -> Result<NdArrayData, PyException> {
    let Some(PyValue::Instance(i)) = args.first() else {
        return Err(PyException::new("TypeError", "expected numpy.ndarray"));
    };
    let drc = i.borrow().native_data.clone().unwrap();
    let g = drc.borrow();
    g.downcast_ref::<NdArrayData>()
        .cloned()
        .ok_or_else(|| PyException::new("RuntimeError", "Invalid ndarray state"))
}

fn ndarray_to_py_list(arr: &NdArrayData) -> PyValue {
    if arr.shape.len() == 2 {
        let (rows, cols) = (arr.shape[0], arr.shape[1]);
        let mut outer = Vec::with_capacity(rows);
        for r in 0..rows {
            let row: Vec<PyValue> = arr.data[r * cols..(r + 1) * cols]
                .iter()
                .map(|&x| PyValue::Float(x))
                .collect();
            outer.push(PyValue::list(row));
        }
        PyValue::list(outer)
    } else {
        PyValue::list(arr.data.iter().map(|&x| PyValue::Float(x)).collect())
    }
}

fn ndarray_arith(
    vm: &mut Vm<'_>,
    cls: Rc<PyClass>,
    args: &[PyValue],
    op: impl Fn(f64, f64) -> f64,
) -> Result<PyValue, PyException> {
    let a = extract_ndarray(args)?;
    let rhs = args.get(1).cloned().unwrap_or(PyValue::Float(0.0));
    let data = if let Some(scalar) = rhs.as_float() {
        a.data.iter().map(|&x| op(x, scalar)).collect()
    } else {
        let (_, b_data) = extract_1d_or_2d_floats(vm, &rhs)?;
        if b_data.len() != a.data.len() {
            return Err(PyException::new(
                "ValueError",
                "operands could not be broadcast together",
            ));
        }
        a.data
            .iter()
            .zip(b_data.iter())
            .map(|(&x, &y)| op(x, y))
            .collect()
    };
    Ok(make_ndarray_instance(
        cls,
        NdArrayData {
            shape: a.shape,
            data,
        },
    ))
}

fn numpy_dot_impl(
    a_shape: &[usize],
    a: &[f64],
    b_shape: &[usize],
    b: &[f64],
) -> Result<PyValue, PyException> {
    if a_shape.len() == 1 && b_shape.len() == 1 {
        if a.len() != b.len() {
            return Err(PyException::new(
                "ValueError",
                format!("shapes ({},) and ({},) not aligned", a.len(), b.len()),
            ));
        }
        let dot: f64 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
        return Ok(PyValue::Float(dot));
    }
    if a_shape.len() == 2 && b_shape.len() == 1 {
        let (r, c) = (a_shape[0], a_shape[1]);
        if c != b.len() {
            return Err(PyException::new(
                "ValueError",
                "matrix-vector shapes not aligned",
            ));
        }
        let mut out = vec![0.0; r];
        for i in 0..r {
            for j in 0..c {
                out[i] += a[i * c + j] * b[j];
            }
        }
        return Ok(make_ndarray_instance(
            make_ndarray_class(),
            NdArrayData {
                shape: vec![r],
                data: out,
            },
        ));
    }
    if a_shape.len() == 2 && b_shape.len() == 2 {
        let (m, k1) = (a_shape[0], a_shape[1]);
        let (k2, n) = (b_shape[0], b_shape[1]);
        if k1 != k2 {
            return Err(PyException::new("ValueError", "matrix shapes not aligned"));
        }
        let mut out = vec![0.0; m * n];
        for i in 0..m {
            for j in 0..n {
                let mut sum = 0.0;
                for k in 0..k1 {
                    sum += a[i * k1 + k] * b[k * n + j];
                }
                out[i * n + j] = sum;
            }
        }
        return Ok(make_ndarray_instance(
            make_ndarray_class(),
            NdArrayData {
                shape: vec![m, n],
                data: out,
            },
        ));
    }
    Err(PyException::new(
        "ValueError",
        "unsupported shapes for np.dot",
    ))
}

pub(crate) fn build_numpy_module() -> PyValue {
    let nd_cls = make_ndarray_class();
    let linalg_mod = PyModule::new("numpy.linalg");
    linalg_mod.borrow_mut().attrs.insert(
        "norm".to_owned(),
        PyValue::native_fn("numpy.linalg.norm", |vm, args, _| {
            let arg = args
                .first()
                .ok_or_else(|| PyException::new("TypeError", "norm() requires 1 argument"))?;
            let (_, data) = extract_1d_or_2d_floats(vm, arg)?;
            let norm = data.iter().map(|x| x * x).sum::<f64>().sqrt();
            Ok(PyValue::Float(norm))
        }),
    );

    let m = PyModule::new("numpy");
    {
        let c_arr = Rc::clone(&nd_cls);
        let c_zeros = Rc::clone(&nd_cls);
        let c_ones = Rc::clone(&nd_cls);
        let c_arange = Rc::clone(&nd_cls);
        let c_linspace = Rc::clone(&nd_cls);
        let c_sqrt = Rc::clone(&nd_cls);
        let mut attrs = m.borrow_mut();

        attrs
            .attrs
            .insert("ndarray".to_owned(), PyValue::Class(nd_cls));
        attrs
            .attrs
            .insert("linalg".to_owned(), PyValue::Module(linalg_mod));

        attrs.attrs.insert(
            "array".to_owned(),
            PyValue::native_fn("numpy.array", move |vm, args, _| {
                let arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "np.array() requires data"))?;
                let (shape, data) = extract_1d_or_2d_floats(vm, arg)?;
                Ok(make_ndarray_instance(
                    Rc::clone(&c_arr),
                    NdArrayData { shape, data },
                ))
            }),
        );

        attrs.attrs.insert(
            "dot".to_owned(),
            PyValue::native_fn("numpy.dot", |vm, args, _| {
                if args.len() < 2 {
                    return Err(PyException::new(
                        "TypeError",
                        "np.dot() requires 2 arguments",
                    ));
                }
                let (sa, da) = extract_1d_or_2d_floats(vm, &args[0])?;
                let (sb, db) = extract_1d_or_2d_floats(vm, &args[1])?;
                numpy_dot_impl(&sa, &da, &sb, &db)
            }),
        );

        attrs.attrs.insert(
            "mean".to_owned(),
            PyValue::native_fn("numpy.mean", |vm, args, _| {
                let (_, data) = extract_1d_or_2d_floats(
                    vm,
                    args.first()
                        .ok_or_else(|| PyException::new("TypeError", "np.mean() missing arg"))?,
                )?;
                let v = if data.is_empty() {
                    0.0
                } else {
                    data.iter().sum::<f64>() / data.len() as f64
                };
                Ok(PyValue::Float(v))
            }),
        );

        attrs.attrs.insert(
            "std".to_owned(),
            PyValue::native_fn("numpy.std", |vm, args, _| {
                let (_, data) = extract_1d_or_2d_floats(
                    vm,
                    args.first()
                        .ok_or_else(|| PyException::new("TypeError", "np.std() missing arg"))?,
                )?;
                Ok(PyValue::Float(compute_std(&data, true)))
            }),
        );

        attrs.attrs.insert(
            "sum".to_owned(),
            PyValue::native_fn("numpy.sum", |vm, args, _| {
                let (_, data) = extract_1d_or_2d_floats(
                    vm,
                    args.first()
                        .ok_or_else(|| PyException::new("TypeError", "np.sum() missing arg"))?,
                )?;
                Ok(PyValue::Float(data.iter().sum()))
            }),
        );

        attrs.attrs.insert(
            "min".to_owned(),
            PyValue::native_fn("numpy.min", |vm, args, _| {
                let (_, data) = extract_1d_or_2d_floats(
                    vm,
                    args.first()
                        .ok_or_else(|| PyException::new("TypeError", "np.min() missing arg"))?,
                )?;
                let v = data.iter().copied().fold(f64::INFINITY, f64::min);
                Ok(PyValue::Float(if v.is_infinite() { 0.0 } else { v }))
            }),
        );

        attrs.attrs.insert(
            "max".to_owned(),
            PyValue::native_fn("numpy.max", |vm, args, _| {
                let (_, data) = extract_1d_or_2d_floats(
                    vm,
                    args.first()
                        .ok_or_else(|| PyException::new("TypeError", "np.max() missing arg"))?,
                )?;
                let v = data.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                Ok(PyValue::Float(if v.is_infinite() { 0.0 } else { v }))
            }),
        );

        attrs.attrs.insert(
            "zeros".to_owned(),
            PyValue::native_fn("numpy.zeros", move |vm, args, _| {
                let shape = parse_numpy_shape(vm, args.first())?;
                let total: usize = shape.iter().product::<usize>().min(10_000);
                Ok(make_ndarray_instance(
                    Rc::clone(&c_zeros),
                    NdArrayData {
                        shape,
                        data: vec![0.0; total],
                    },
                ))
            }),
        );

        attrs.attrs.insert(
            "ones".to_owned(),
            PyValue::native_fn("numpy.ones", move |vm, args, _| {
                let shape = parse_numpy_shape(vm, args.first())?;
                let total: usize = shape.iter().product::<usize>().min(10_000);
                Ok(make_ndarray_instance(
                    Rc::clone(&c_ones),
                    NdArrayData {
                        shape,
                        data: vec![1.0; total],
                    },
                ))
            }),
        );

        attrs.attrs.insert(
            "arange".to_owned(),
            PyValue::native_fn("numpy.arange", move |_, args, _| {
                let (start, stop, step) = match args.len() {
                    1 => (0.0, args[0].as_float().unwrap_or(0.0), 1.0),
                    2 => (
                        args[0].as_float().unwrap_or(0.0),
                        args[1].as_float().unwrap_or(0.0),
                        1.0,
                    ),
                    _ => (
                        args.first().and_then(PyValue::as_float).unwrap_or(0.0),
                        args.get(1).and_then(PyValue::as_float).unwrap_or(0.0),
                        args.get(2).and_then(PyValue::as_float).unwrap_or(1.0),
                    ),
                };
                let mut data = Vec::new();
                if step != 0.0 {
                    let mut x = start;
                    while ((step > 0.0 && x < stop) || (step < 0.0 && x > stop))
                        && data.len() < 10_000
                    {
                        data.push(x);
                        x += step;
                    }
                }
                let len = data.len();
                Ok(make_ndarray_instance(
                    Rc::clone(&c_arange),
                    NdArrayData {
                        shape: vec![len],
                        data,
                    },
                ))
            }),
        );

        attrs.attrs.insert(
            "linspace".to_owned(),
            PyValue::native_fn("numpy.linspace", move |_, args, kwargs| {
                let start = args.first().and_then(PyValue::as_float).unwrap_or(0.0);
                let stop = args.get(1).and_then(PyValue::as_float).unwrap_or(1.0);
                let num = args
                    .get(2)
                    .or_else(|| kwargs.get("num"))
                    .and_then(PyValue::as_int)
                    .unwrap_or(50)
                    .clamp(0, 10_000) as usize;
                let data: Vec<f64> = if num <= 1 {
                    if num == 1 { vec![start] } else { Vec::new() }
                } else {
                    (0..num)
                        .map(|i| start + (stop - start) * (i as f64 / (num - 1) as f64))
                        .collect()
                };
                Ok(make_ndarray_instance(
                    Rc::clone(&c_linspace),
                    NdArrayData {
                        shape: vec![data.len()],
                        data,
                    },
                ))
            }),
        );

        attrs.attrs.insert(
            "sqrt".to_owned(),
            PyValue::native_fn("numpy.sqrt", move |vm, args, _| {
                let arg = args
                    .first()
                    .ok_or_else(|| PyException::new("TypeError", "np.sqrt() missing arg"))?;
                if let Some(f) = arg.as_float() {
                    return Ok(PyValue::Float(f.sqrt()));
                }
                let (shape, data) = extract_1d_or_2d_floats(vm, arg)?;
                Ok(make_ndarray_instance(
                    Rc::clone(&c_sqrt),
                    NdArrayData {
                        shape,
                        data: data.into_iter().map(f64::sqrt).collect(),
                    },
                ))
            }),
        );
    }
    PyValue::Module(m)
}

fn parse_numpy_shape(vm: &mut Vm<'_>, arg: Option<&PyValue>) -> Result<Vec<usize>, PyException> {
    match arg {
        None => Ok(vec![0]),
        Some(v) => {
            if let Some(n) = v.as_int() {
                Ok(vec![n.max(0) as usize])
            } else {
                let dims = vm.to_iterable_vec(v)?;
                Ok(dims
                    .into_iter()
                    .map(|d| d.as_int().unwrap_or(0).max(0) as usize)
                    .collect())
            }
        }
    }
}

// ==================== hana_ml.visualizers.unified_report ====================

fn compute_unified_report(df: &DfData) -> (DfData, NotebookChartOutput) {
    let columns = vec![
        "COLUMN".to_owned(),
        "COUNT".to_owned(),
        "NULL_COUNT".to_owned(),
        "DISTINCT".to_owned(),
        "MIN".to_owned(),
        "MAX".to_owned(),
        "MEAN".to_owned(),
    ];
    let mut rows = Vec::with_capacity(df.columns.len());
    let mut numeric_chart_series: Vec<NotebookChartSeries> = Vec::new();
    let mut fallback_chart_series: Vec<NotebookChartSeries> = Vec::new();

    for (ci, col) in df.columns.iter().enumerate() {
        let mut count = 0i64;
        let mut null_count = 0i64;
        let mut distinct: Vec<PyValue> = Vec::new();
        let mut nums: Vec<f64> = Vec::new();
        let mut min_val: Option<PyValue> = None;
        let mut max_val: Option<PyValue> = None;

        for row in &df.rows {
            let v = row.get(ci).cloned().unwrap_or(PyValue::None);
            if matches!(v, PyValue::None) {
                null_count += 1;
                continue;
            }
            count += 1;
            if !distinct.iter().any(|d| d.py_eq(&v)) {
                distinct.push(v.clone());
            }
            if let Some(f) = v.as_float()
                && !matches!(v, PyValue::Bool(_))
            {
                nums.push(f);
            }
            min_val = match min_val {
                None => Some(v.clone()),
                Some(cur) => {
                    if v.py_cmp(&cur).unwrap_or(Ordering::Equal) == Ordering::Less {
                        Some(v.clone())
                    } else {
                        Some(cur)
                    }
                }
            };
            max_val = match max_val {
                None => Some(v),
                Some(cur) => {
                    if v.py_cmp(&cur).unwrap_or(Ordering::Equal) == Ordering::Greater {
                        Some(v)
                    } else {
                        Some(cur)
                    }
                }
            };
        }

        let mean_val = if nums.is_empty() {
            PyValue::None
        } else {
            let mean = nums.iter().sum::<f64>() / nums.len() as f64;
            let rounded = (mean * 1000.0).round() / 1000.0;
            numeric_chart_series.push(NotebookChartSeries {
                label: col.clone(),
                value: rounded,
            });
            PyValue::Float(rounded)
        };
        fallback_chart_series.push(NotebookChartSeries {
            label: col.clone(),
            value: count as f64,
        });

        rows.push(vec![
            PyValue::Str(col.clone()),
            PyValue::Int(count),
            PyValue::Int(null_count),
            PyValue::Int(distinct.len() as i64),
            min_val.unwrap_or(PyValue::None),
            max_val.unwrap_or(PyValue::None),
            mean_val,
        ]);
    }

    let title = df
        .title
        .as_ref()
        .map(|t| format!("UnifiedReport: {t}"))
        .unwrap_or_else(|| "SAP HANA Cloud UnifiedReport Summary".to_owned());

    let summary = DfData {
        columns,
        rows,
        title: Some(title.clone()),
    };

    let (series, y_label) = if !numeric_chart_series.is_empty() {
        (numeric_chart_series, "Mean Value")
    } else {
        (fallback_chart_series, "Non-Null Count")
    };

    let chart = NotebookChartOutput {
        title,
        kind: "bar".to_owned(),
        x_label: Some("Column".to_owned()),
        y_label: Some(y_label.to_owned()),
        series,
    };
    (summary, chart)
}

pub(crate) fn build_unified_report_module() -> PyValue {
    let df_cls = make_dataframe_class();
    let cls = PyClass::new("UnifiedReport", Vec::new());
    {
        let cls_new = Rc::clone(&cls);
        let df_sum = Rc::clone(&df_cls);
        let df_tbl = Rc::clone(&df_cls);
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("UnifiedReport.__new__", move |_, args, kwargs| {
                let df_arg = args
                    .get(1)
                    .or_else(|| kwargs.get("obj"))
                    .or_else(|| kwargs.get("data"))
                    .ok_or_else(|| {
                        PyException::new(
                            "TypeError",
                            "UnifiedReport() requires a DataFrame or model",
                        )
                    })?;
                let source_df = if let PyValue::Instance(inst) = df_arg
                    && let Some(rc) = inst.borrow().native_data.clone()
                    && let Some(state) = rc.borrow().downcast_ref::<TreeEnsembleState>()
                {
                    state.feature_importances_data()?.table
                } else {
                    extract_df_data(df_arg)?
                };
                Ok(PyInstance::with_native(
                    Rc::clone(&cls_new),
                    Rc::new(RefCell::new(UnifiedReportData {
                        source_df,
                        summary: None,
                        chart: None,
                    })),
                ))
            }),
        );

        attrs.insert(
            "build".to_owned(),
            PyValue::native_fn("UnifiedReport.build", |_, args, kwargs| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected UnifiedReport"));
                };
                let key_col = kwargs.get("key").map(|v| v.to_str_basic());
                let drc = inst.borrow().native_data.clone().unwrap();
                {
                    let mut g = drc.borrow_mut();
                    let ur = g.downcast_mut::<UnifiedReportData>().unwrap();
                    let mut df_for_report = ur.source_df.clone();
                    if let Some(ref k) = key_col
                        && df_for_report.columns.len() > 1
                        && let Some(ki) = df_for_report.col_index(k)
                    {
                        df_for_report.columns.remove(ki);
                        for row in &mut df_for_report.rows {
                            if ki < row.len() {
                                row.remove(ki);
                            }
                        }
                    }
                    let (summary, chart) = compute_unified_report(&df_for_report);
                    ur.summary = Some(summary);
                    ur.chart = Some(chart);
                }
                Ok(args[0].clone())
            }),
        );

        attrs.insert(
            "display".to_owned(),
            PyValue::native_fn("UnifiedReport.display", |vm, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected UnifiedReport"));
                };
                let drc = inst.borrow().native_data.clone().unwrap();
                let (rendered, chart_opt) = {
                    let mut g = drc.borrow_mut();
                    let ur = g.downcast_mut::<UnifiedReportData>().unwrap();
                    if ur.summary.is_none() {
                        let (s, c) = compute_unified_report(&ur.source_df);
                        ur.summary = Some(s);
                        ur.chart = Some(c);
                    }
                    (
                        ur.summary.as_ref().unwrap().format_table(),
                        ur.chart.clone(),
                    )
                };
                if let Some(ch) = chart_opt {
                    vm.pending_charts.push(ch);
                }
                vm.console.push(ConsoleLevel::Info, rendered);
                Ok(PyValue::None)
            }),
        );

        attrs.insert(
            "summary".to_owned(),
            PyValue::native_fn("UnifiedReport.summary", move |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected UnifiedReport"));
                };
                let drc = inst.borrow().native_data.clone().unwrap();
                let summary = {
                    let mut g = drc.borrow_mut();
                    let ur = g.downcast_mut::<UnifiedReportData>().unwrap();
                    if ur.summary.is_none() {
                        let (s, c) = compute_unified_report(&ur.source_df);
                        ur.summary = Some(s);
                        ur.chart = Some(c);
                    }
                    ur.summary.clone().unwrap()
                };
                Ok(make_dataframe_instance(Rc::clone(&df_sum), summary))
            }),
        );

        attrs.insert(
            "to_table".to_owned(),
            PyValue::native_fn("UnifiedReport.to_table", move |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected UnifiedReport"));
                };
                let drc = inst.borrow().native_data.clone().unwrap();
                let summary = {
                    let mut g = drc.borrow_mut();
                    let ur = g.downcast_mut::<UnifiedReportData>().unwrap();
                    if ur.summary.is_none() {
                        let (s, c) = compute_unified_report(&ur.source_df);
                        ur.summary = Some(s);
                        ur.chart = Some(c);
                    }
                    ur.summary.clone().unwrap()
                };
                Ok(make_dataframe_instance(Rc::clone(&df_tbl), summary))
            }),
        );

        attrs.insert(
            "to_chart".to_owned(),
            PyValue::native_fn("UnifiedReport.to_chart", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected UnifiedReport"));
                };
                let drc = inst.borrow().native_data.clone().unwrap();
                let chart = {
                    let mut g = drc.borrow_mut();
                    let ur = g.downcast_mut::<UnifiedReportData>().unwrap();
                    if ur.chart.is_none() {
                        let (s, c) = compute_unified_report(&ur.source_df);
                        ur.summary = Some(s);
                        ur.chart = Some(c);
                    }
                    ur.chart.clone().unwrap()
                };
                Ok(make_chart_spec_instance(chart))
            }),
        );

        attrs.insert(
            "__str__".to_owned(),
            PyValue::native_fn("UnifiedReport.__str__", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Ok(PyValue::Str("UnifiedReport()".to_owned()));
                };
                let drc = inst.borrow().native_data.clone().unwrap();
                let mut g = drc.borrow_mut();
                let ur = g.downcast_mut::<UnifiedReportData>().unwrap();
                if ur.summary.is_none() {
                    let (s, c) = compute_unified_report(&ur.source_df);
                    ur.summary = Some(s);
                    ur.chart = Some(c);
                }
                Ok(PyValue::Str(ur.summary.as_ref().unwrap().format_table()))
            }),
        );
        let str_fn = attrs.get("__str__").cloned().unwrap();
        attrs.insert("__repr__".to_owned(), str_fn);
    }

    let m = PyModule::new("hana_ml.visualizers.unified_report");
    m.borrow_mut()
        .attrs
        .insert("UnifiedReport".to_owned(), PyValue::Class(cls));
    PyValue::Module(m)
}

pub(crate) fn build_hana_ml_visualizers_pkg() -> PyValue {
    let m = PyModule::new("hana_ml.visualizers");
    {
        let mut a = m.borrow_mut();
        a.attrs
            .insert("unified_report".to_owned(), build_unified_report_module());
        a.attrs.insert("eda".to_owned(), build_hana_ml_eda_module());
        a.attrs.insert(
            "model_debriefing".to_owned(),
            build_hana_ml_model_debriefing_module(),
        );
    }
    PyValue::Module(m)
}

// ==================== hana_ml.algorithms.pal.partition ====================

struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed ^ 0xA076_1D64_78BD_642F
            },
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn shuffle<T>(&mut self, slice: &mut [T]) {
        for i in (1..slice.len()).rev() {
            let j = (self.next_u64() as usize) % (i + 1);
            slice.swap(i, j);
        }
    }
}

pub(crate) fn build_pal_partition_module() -> PyValue {
    let df_cls = make_dataframe_class();
    let m = PyModule::new("hana_ml.algorithms.pal.partition");
    m.borrow_mut().attrs.insert(
        "train_test_split".to_owned(),
        PyValue::native_fn("train_test_split", move |_, args, kwargs| {
            let data_arg = args.first().or_else(|| kwargs.get("data")).ok_or_else(|| {
                PyException::new("TypeError", "train_test_split() requires 'data'")
            })?;
            let df = extract_df_data(data_arg)?;
            let train_pct = kwargs
                .get("training_percentage")
                .or_else(|| args.get(1))
                .and_then(PyValue::as_float)
                .or_else(|| {
                    kwargs
                        .get("testing_percentage")
                        .or_else(|| kwargs.get("test_size"))
                        .and_then(PyValue::as_float)
                        .map(|t| 1.0 - t)
                })
                .unwrap_or(0.8)
                .clamp(0.05, 0.95);
            let seed = kwargs
                .get("random_seed")
                .or_else(|| kwargs.get("seed"))
                .or_else(|| args.get(2))
                .and_then(PyValue::as_int)
                .unwrap_or(42) as u64;

            let n = df.rows.len();
            let mut indices: Vec<usize> = (0..n).collect();
            let mut rng = DeterministicRng::new(seed);
            rng.shuffle(&mut indices);

            let split = if n <= 1 {
                n
            } else {
                ((n as f64) * train_pct).round().clamp(1.0, (n - 1) as f64) as usize
            };

            let train_rows: Vec<Vec<PyValue>> = indices[..split]
                .iter()
                .map(|&i| df.rows[i].clone())
                .collect();
            let test_rows: Vec<Vec<PyValue>> = indices[split..]
                .iter()
                .map(|&i| df.rows[i].clone())
                .collect();

            let train_df = make_dataframe_instance(
                Rc::clone(&df_cls),
                DfData {
                    columns: df.columns.clone(),
                    rows: train_rows,
                    title: Some("train".to_owned()),
                },
            );
            let test_df = make_dataframe_instance(
                Rc::clone(&df_cls),
                DfData {
                    columns: df.columns,
                    rows: test_rows,
                    title: Some("test".to_owned()),
                },
            );
            Ok(PyValue::Tuple(vec![train_df, test_df]))
        }),
    );
    PyValue::Module(m)
}

// ==================== hana_ml.algorithms.pal.trees ====================

#[derive(Clone)]
enum TreeNode {
    Leaf {
        probs: Vec<f64>,
    },
    Split {
        feature: usize,
        threshold: f64,
        left: Box<TreeNode>,
        right: Box<TreeNode>,
    },
}

impl TreeNode {
    fn predict_probs(&self, row: &[f64]) -> &[f64] {
        match self {
            TreeNode::Leaf { probs, .. } => probs,
            TreeNode::Split {
                feature,
                threshold,
                left,
                right,
            } => {
                let val = row.get(*feature).copied().unwrap_or(0.0);
                if val <= *threshold {
                    left.predict_probs(row)
                } else {
                    right.predict_probs(row)
                }
            }
        }
    }
}

fn weighted_gini(weights: &[f64], labels: &[usize], idxs: &[usize], n_classes: usize) -> f64 {
    let mut class_w = vec![0.0; n_classes];
    let mut total = 0.0;
    for &i in idxs {
        class_w[labels[i]] += weights[i];
        total += weights[i];
    }
    if total <= 1e-12 {
        return 0.0;
    }
    let sum_sq: f64 = class_w.iter().map(|w| (w / total).powi(2)).sum();
    1.0 - sum_sq
}

#[allow(clippy::too_many_arguments)]
fn build_decision_tree(
    x: &[Vec<f64>],
    y: &[usize],
    weights: &[f64],
    idxs: &[usize],
    n_classes: usize,
    feature_subset: &[usize],
    depth: usize,
    max_depth: usize,
    importances: &mut [f64],
) -> TreeNode {
    let mut class_w = vec![0.0; n_classes];
    let mut total_w = 0.0;
    for &i in idxs {
        class_w[y[i]] += weights[i];
        total_w += weights[i];
    }
    let probs: Vec<f64> = if total_w > 1e-12 {
        class_w.iter().map(|w| w / total_w).collect()
    } else {
        vec![1.0 / (n_classes.max(1) as f64); n_classes]
    };

    let parent_gini = weighted_gini(weights, y, idxs, n_classes);
    if depth >= max_depth || idxs.len() < 2 || parent_gini <= 1e-9 {
        return TreeNode::Leaf { probs };
    }

    let mut best_gain = 0.0;
    let mut best_feat = None;
    let mut best_thresh = 0.0;
    let mut best_left = Vec::new();
    let mut best_right = Vec::new();

    for &f in feature_subset {
        let mut vals: Vec<f64> = idxs.iter().map(|&i| x[i][f]).collect();
        vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
        vals.dedup_by(|a, b| (*a - *b).abs() < 1e-12);
        if vals.len() < 2 {
            continue;
        }
        // Check candidate midpoints (capped for fast deterministic execution)
        let step = (vals.len() / 12).max(1);
        for k in (0..vals.len() - 1).step_by(step) {
            let thresh = 0.5 * (vals[k] + vals[k + 1]);
            let mut left_idx = Vec::new();
            let mut right_idx = Vec::new();
            let mut left_w = 0.0;
            let mut right_w = 0.0;
            for &i in idxs {
                if x[i][f] <= thresh {
                    left_idx.push(i);
                    left_w += weights[i];
                } else {
                    right_idx.push(i);
                    right_w += weights[i];
                }
            }
            if left_idx.is_empty() || right_idx.is_empty() {
                continue;
            }
            let gl = weighted_gini(weights, y, &left_idx, n_classes);
            let gr = weighted_gini(weights, y, &right_idx, n_classes);
            let weighted_child = (left_w * gl + right_w * gr) / total_w.max(1e-12);
            let gain = (parent_gini - weighted_child) * total_w;
            if gain > best_gain {
                best_gain = gain;
                best_feat = Some(f);
                best_thresh = thresh;
                best_left = left_idx;
                best_right = right_idx;
            }
        }
    }

    let Some(f) = best_feat else {
        return TreeNode::Leaf { probs };
    };

    importances[f] += best_gain;
    let left = build_decision_tree(
        x,
        y,
        weights,
        &best_left,
        n_classes,
        feature_subset,
        depth + 1,
        max_depth,
        importances,
    );
    let right = build_decision_tree(
        x,
        y,
        weights,
        &best_right,
        n_classes,
        feature_subset,
        depth + 1,
        max_depth,
        importances,
    );
    TreeNode::Split {
        feature: f,
        threshold: best_thresh,
        left: Box::new(left),
        right: Box::new(right),
    }
}

#[derive(Clone)]
struct TreeEnsembleState {
    model_name: String,
    is_boosted: bool,
    n_estimators: usize,
    max_depth: usize,
    learning_rate: f64,
    random_seed: u64,
    feature_names: Vec<String>,
    cat_encodings: Vec<BTreeMap<String, f64>>,
    label_col: String,
    classes: Vec<PyValue>,
    trees: Vec<(TreeNode, f64)>,
    importances: Vec<f64>,
}

impl TreeEnsembleState {
    fn encode_feature_val(&self, feat_pos: usize, val: &PyValue) -> f64 {
        if let Some(f) = val.as_float() {
            return f;
        }
        if let PyValue::Str(s) = val
            && let Some(map) = self.cat_encodings.get(feat_pos)
            && let Some(&code) = map.get(s)
        {
            return code;
        }
        0.0
    }

    fn fit(
        &mut self,
        df: &DfData,
        explicit_features: Option<Vec<String>>,
        label_col: String,
        key_col: Option<&str>,
    ) -> Result<(), PyException> {
        let label_idx = df.col_index(&label_col).ok_or_else(|| {
            PyException::new("KeyError", format!("Label column '{label_col}' not found"))
        })?;

        let feature_cols: Vec<String> = match explicit_features {
            Some(cols) if !cols.is_empty() => cols,
            _ => df
                .columns
                .iter()
                .enumerate()
                .filter(|(ci, c)| {
                    *ci != label_idx
                        && key_col.is_none_or(|k| !c.eq_ignore_ascii_case(k))
                        && !c.eq_ignore_ascii_case("PASSENGER_ID")
                        && !c.eq_ignore_ascii_case("ID")
                        && df
                            .rows
                            .iter()
                            .any(|r| !matches!(r.get(*ci), None | Some(PyValue::None)))
                })
                .map(|(_, c)| c.clone())
                .collect(),
        };
        if feature_cols.is_empty() {
            return Err(PyException::new(
                "ValueError",
                "No feature columns available for training",
            ));
        }

        let mut feat_indices = Vec::with_capacity(feature_cols.len());
        for fc in &feature_cols {
            let fi = df.col_index(fc).ok_or_else(|| {
                PyException::new("KeyError", format!("Feature column '{fc}' not found"))
            })?;
            feat_indices.push(fi);
        }

        // Build deterministic categorical encodings for non-numeric columns
        let mut cat_encodings: Vec<BTreeMap<String, f64>> =
            vec![BTreeMap::new(); feature_cols.len()];
        for (pos, &fi) in feat_indices.iter().enumerate() {
            for row in &df.rows {
                if let Some(PyValue::Str(s)) = row.get(fi)
                    && !cat_encodings[pos].contains_key(s)
                {
                    let next_code = (cat_encodings[pos].len() + 1) as f64;
                    cat_encodings[pos].insert(s.clone(), next_code);
                }
            }
        }
        self.cat_encodings = cat_encodings;

        let mut classes: Vec<PyValue> = Vec::new();
        let mut x: Vec<Vec<f64>> = Vec::with_capacity(df.rows.len());
        let mut y: Vec<usize> = Vec::with_capacity(df.rows.len());

        for row in &df.rows {
            let lbl = row.get(label_idx).cloned().unwrap_or(PyValue::None);
            if matches!(lbl, PyValue::None) {
                continue;
            }
            let c_idx = match classes.iter().position(|c| c.py_eq(&lbl)) {
                Some(i) => i,
                None => {
                    classes.push(lbl);
                    classes.len() - 1
                }
            };
            let feat_row: Vec<f64> = feat_indices
                .iter()
                .enumerate()
                .map(|(pos, &fi)| {
                    let v = row.get(fi).unwrap_or(&PyValue::None);
                    self.encode_feature_val(pos, v)
                })
                .collect();
            x.push(feat_row);
            y.push(c_idx);
        }

        if x.is_empty() || classes.is_empty() {
            return Err(PyException::new("ValueError", "Training dataset is empty"));
        }

        let n = x.len();
        let n_feats = feature_cols.len();
        let n_classes = classes.len();
        let mut rng = DeterministicRng::new(self.random_seed);
        let mut importances = vec![0.0; n_feats];
        let mut trees = Vec::with_capacity(self.n_estimators);

        if self.is_boosted {
            // Boosted multi-class tree ensemble (SAMME-style weighting)
            let mut weights = vec![1.0 / n as f64; n];
            let all_feats: Vec<usize> = (0..n_feats).collect();
            let all_idxs: Vec<usize> = (0..n).collect();

            for _ in 0..self.n_estimators {
                let mut tree_imp = vec![0.0; n_feats];
                let tree = build_decision_tree(
                    &x,
                    &y,
                    &weights,
                    &all_idxs,
                    n_classes,
                    &all_feats,
                    0,
                    self.max_depth,
                    &mut tree_imp,
                );
                let mut err = 0.0;
                let mut wrong = vec![false; n];
                for i in 0..n {
                    let probs = tree.predict_probs(&x[i]);
                    let pred = probs
                        .iter()
                        .enumerate()
                        .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(Ordering::Equal))
                        .map(|(idx, _)| idx)
                        .unwrap_or(0);
                    if pred != y[i] {
                        err += weights[i];
                        wrong[i] = true;
                    }
                }
                let clipped_err = err.clamp(1e-6, 1.0 - 1e-6);
                let alpha = self.learning_rate
                    * (((1.0 - clipped_err) / clipped_err).ln()
                        + ((n_classes.saturating_sub(1)).max(1) as f64).ln())
                    .max(0.05);
                for (fi, gain) in tree_imp.iter().enumerate() {
                    importances[fi] += gain * alpha;
                }
                for i in 0..n {
                    if wrong[i] {
                        weights[i] *= alpha.exp();
                    }
                }
                let wsum: f64 = weights.iter().sum::<f64>().max(1e-12);
                for w in &mut weights {
                    *w /= wsum;
                }
                trees.push((tree, alpha));
            }
        } else {
            // Random Decision Trees ensemble with deterministic bootstrap + feature sampling
            let weights = vec![1.0; n];
            let sub_feats = ((n_feats as f64).sqrt().ceil() as usize).clamp(1, n_feats);
            for t in 0..self.n_estimators {
                let sample_idxs: Vec<usize> = if t == 0 {
                    (0..n).collect()
                } else {
                    (0..n).map(|_| (rng.next_u64() as usize) % n).collect()
                };
                let mut feat_order: Vec<usize> = (0..n_feats).collect();
                if t > 0 && sub_feats < n_feats {
                    rng.shuffle(&mut feat_order);
                    feat_order.truncate(sub_feats);
                }
                let tree = build_decision_tree(
                    &x,
                    &y,
                    &weights,
                    &sample_idxs,
                    n_classes,
                    &feat_order,
                    0,
                    self.max_depth,
                    &mut importances,
                );
                trees.push((tree, 1.0));
            }
        }

        // Normalize feature importances to sum to 1.0
        let imp_sum: f64 = importances.iter().sum();
        if imp_sum > 1e-12 {
            for v in &mut importances {
                *v /= imp_sum;
            }
        } else {
            let uniform = 1.0 / n_feats as f64;
            importances.fill(uniform);
        }

        self.feature_names = feature_cols;
        self.label_col = label_col;
        self.classes = classes;
        self.trees = trees;
        self.importances = importances;
        Ok(())
    }

    fn predict_rows(
        &self,
        df: &DfData,
        explicit_features: Option<Vec<String>>,
    ) -> Result<Vec<(PyValue, f64)>, PyException> {
        if self.trees.is_empty() {
            return Err(PyException::new(
                "RuntimeError",
                format!("{} must be fitted before predict()", self.model_name),
            ));
        }
        let cols = explicit_features.unwrap_or_else(|| self.feature_names.clone());
        let mut feat_indices = Vec::with_capacity(cols.len());
        for fc in &cols {
            let fi = df.col_index(fc).ok_or_else(|| {
                PyException::new("KeyError", format!("Feature column '{fc}' not found"))
            })?;
            feat_indices.push(fi);
        }
        let n_classes = self.classes.len();
        let mut preds = Vec::with_capacity(df.rows.len());
        for row in &df.rows {
            let x: Vec<f64> = feat_indices
                .iter()
                .enumerate()
                .map(|(pos, &fi)| {
                    let v = row.get(fi).unwrap_or(&PyValue::None);
                    self.encode_feature_val(pos, v)
                })
                .collect();
            let mut votes = vec![0.0; n_classes];
            let mut total_w = 0.0;
            for (tree, w) in &self.trees {
                let probs = tree.predict_probs(&x);
                for (ci, p) in probs.iter().enumerate() {
                    votes[ci] += p * w;
                }
                total_w += w;
            }
            let (best_ci, best_v) = votes
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(Ordering::Equal))
                .map(|(i, v)| (i, *v))
                .unwrap_or((0, 0.0));
            let conf = if total_w > 1e-12 {
                ((best_v / total_w) * 10_000.0).round() / 10_000.0
            } else {
                0.0
            };
            preds.push((self.classes[best_ci].clone(), conf));
        }
        Ok(preds)
    }

    fn feature_importances_data(&self) -> Result<FeatureImportanceData, PyException> {
        if self.feature_names.is_empty() {
            return Err(PyException::new(
                "RuntimeError",
                format!(
                    "{} must be fitted before accessing feature_importances()",
                    self.model_name
                ),
            ));
        }
        let mut pairs: Vec<(String, f64)> = self
            .feature_names
            .iter()
            .cloned()
            .zip(self.importances.iter().copied())
            .collect();
        pairs.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal));

        let rows: Vec<Vec<PyValue>> = pairs
            .iter()
            .map(|(name, imp)| {
                vec![
                    PyValue::Str(name.clone()),
                    PyValue::Float((imp * 10_000.0).round() / 10_000.0),
                ]
            })
            .collect();

        let title = format!("{} Feature Importances", self.model_name);
        let table = DfData {
            columns: vec!["FEATURE".to_owned(), "IMPORTANCE".to_owned()],
            rows,
            title: Some(title.clone()),
        };
        let chart = NotebookChartOutput {
            title,
            kind: "bar".to_owned(),
            x_label: Some("Feature".to_owned()),
            y_label: Some("Importance".to_owned()),
            series: pairs
                .into_iter()
                .map(|(label, value)| NotebookChartSeries {
                    label,
                    value: (value * 10_000.0).round() / 10_000.0,
                })
                .collect(),
        };
        Ok(FeatureImportanceData { table, chart })
    }
}

fn make_feature_importance_instance(df_cls: Rc<PyClass>, fi: FeatureImportanceData) -> PyValue {
    let cls = PyClass::new("FeatureImportances", Vec::new());
    {
        let df_tbl = Rc::clone(&df_cls);
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "to_table".to_owned(),
            PyValue::native_fn("FeatureImportances.to_table", move |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected FeatureImportances"));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<FeatureImportanceData>().unwrap();
                Ok(make_dataframe_instance(
                    Rc::clone(&df_tbl),
                    data.table.clone(),
                ))
            }),
        );

        let to_tbl_fn = attrs.get("to_table").cloned().unwrap();
        attrs.insert("collect".to_owned(), to_tbl_fn);

        attrs.insert(
            "to_chart".to_owned(),
            PyValue::native_fn("FeatureImportances.to_chart", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected FeatureImportances"));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<FeatureImportanceData>().unwrap();
                Ok(make_chart_spec_instance(data.chart.clone()))
            }),
        );

        attrs.insert(
            "to_dict".to_owned(),
            PyValue::native_fn("FeatureImportances.to_dict", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::list(Vec::new()));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<FeatureImportanceData>().unwrap();
                let rows: Vec<PyValue> = (0..data.table.rows.len())
                    .map(|r| data.table.row_to_dict(r))
                    .collect();
                Ok(PyValue::list(rows))
            }),
        );

        attrs.insert(
            "__len__".to_owned(),
            PyValue::native_fn("FeatureImportances.__len__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Int(0));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<FeatureImportanceData>().unwrap();
                Ok(PyValue::Int(data.table.rows.len() as i64))
            }),
        );

        attrs.insert(
            "__getitem__".to_owned(),
            PyValue::native_fn("FeatureImportances.__getitem__", |_, args, _| {
                let (Some(PyValue::Instance(i)), Some(idx)) = (args.first(), args.get(1)) else {
                    return Err(PyException::new(
                        "TypeError",
                        "FeatureImportances.__getitem__",
                    ));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<FeatureImportanceData>().unwrap();
                let n = idx
                    .as_int()
                    .ok_or_else(|| PyException::new("TypeError", "index must be integer"))?;
                let len = data.table.rows.len() as i64;
                let pos = if n < 0 { len + n } else { n };
                if pos < 0 || pos >= len {
                    return Err(PyException::new("IndexError", "index out of range"));
                }
                Ok(data.table.row_to_dict(pos as usize))
            }),
        );

        attrs.insert(
            "__str__".to_owned(),
            PyValue::native_fn("FeatureImportances.__str__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Str("FeatureImportances()".to_owned()));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<FeatureImportanceData>().unwrap();
                Ok(PyValue::Str(data.table.format_table()))
            }),
        );
        let str_fn = attrs.get("__str__").cloned().unwrap();
        attrs.insert("__repr__".to_owned(), str_fn);
    }

    PyInstance::with_native(cls, Rc::new(RefCell::new(fi)))
}

fn make_tree_classifier_class(
    class_name: &'static str,
    is_boosted: bool,
    df_cls: Rc<PyClass>,
) -> Rc<PyClass> {
    let cls = PyClass::new(class_name, Vec::new());
    {
        let cls_new = Rc::clone(&cls);
        let df_pred = Rc::clone(&df_cls);
        let df_fi = Rc::clone(&df_cls);
        let df_fi_prop = Rc::clone(&df_cls);
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn(format!("{class_name}.__new__"), move |_, _, kwargs| {
                let n_estimators = kwargs
                    .get("n_estimators")
                    .and_then(PyValue::as_int)
                    .unwrap_or(5)
                    .clamp(1, 25) as usize;
                let max_depth = kwargs
                    .get("max_depth")
                    .and_then(PyValue::as_int)
                    .unwrap_or(3)
                    .clamp(1, 5) as usize;
                let learning_rate = kwargs
                    .get("learning_rate")
                    .and_then(PyValue::as_float)
                    .unwrap_or(0.3)
                    .clamp(0.01, 2.0);
                let random_seed = kwargs
                    .get("random_seed")
                    .or_else(|| kwargs.get("seed"))
                    .and_then(PyValue::as_int)
                    .unwrap_or(42) as u64;
                let state = TreeEnsembleState {
                    model_name: class_name.to_owned(),
                    is_boosted,
                    n_estimators,
                    max_depth,
                    learning_rate,
                    random_seed,
                    feature_names: Vec::new(),
                    cat_encodings: Vec::new(),
                    label_col: String::new(),
                    classes: Vec::new(),
                    trees: Vec::new(),
                    importances: Vec::new(),
                };
                Ok(PyInstance::with_native(
                    Rc::clone(&cls_new),
                    Rc::new(RefCell::new(state)),
                ))
            }),
        );

        attrs.insert(
            "fit".to_owned(),
            PyValue::native_fn(format!("{class_name}.fit"), |vm, args, kwargs| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new(
                        "TypeError",
                        "expected classifier instance",
                    ));
                };
                let data_arg = args.get(1).or_else(|| kwargs.get("data")).ok_or_else(|| {
                    PyException::new("TypeError", "fit() requires 'data' DataFrame")
                })?;
                let df = extract_df_data(data_arg)?;
                let features = kwargs
                    .get("features")
                    .or_else(|| args.get(2))
                    .filter(|v| !matches!(v, PyValue::None))
                    .map(|v| {
                        vm.to_iterable_vec(v)
                            .map(|items| items.into_iter().map(|x| x.to_str_basic()).collect())
                    })
                    .transpose()?;
                let label_col = kwargs
                    .get("label")
                    .or_else(|| kwargs.get("dependent_variable"))
                    .or_else(|| args.get(3))
                    .map(|v| v.to_str_basic())
                    .or_else(|| df.columns.last().cloned())
                    .ok_or_else(|| {
                        PyException::new("TypeError", "fit() requires 'label' column")
                    })?;
                let key_col = kwargs.get("key").map(|v| v.to_str_basic());

                let drc = inst.borrow().native_data.clone().unwrap();
                {
                    let mut g = drc.borrow_mut();
                    let state = g.downcast_mut::<TreeEnsembleState>().unwrap();
                    state.fit(&df, features, label_col, key_col.as_deref())?;
                }
                Ok(args[0].clone())
            }),
        );

        attrs.insert(
            "predict".to_owned(),
            PyValue::native_fn(format!("{class_name}.predict"), move |vm, args, kwargs| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new(
                        "TypeError",
                        "expected classifier instance",
                    ));
                };
                let data_arg = args.get(1).or_else(|| kwargs.get("data")).ok_or_else(|| {
                    PyException::new("TypeError", "predict() requires 'data' DataFrame")
                })?;
                let df = extract_df_data(data_arg)?;
                let features = kwargs
                    .get("features")
                    .or_else(|| args.get(2))
                    .filter(|v| !matches!(v, PyValue::None))
                    .map(|v| {
                        vm.to_iterable_vec(v)
                            .map(|items| items.into_iter().map(|x| x.to_str_basic()).collect())
                    })
                    .transpose()?;

                let drc = inst.borrow().native_data.clone().unwrap();
                let preds = {
                    let g = drc.borrow();
                    let state = g.downcast_ref::<TreeEnsembleState>().unwrap();
                    state.predict_rows(&df, features)?
                };
                let key_idx = kwargs
                    .get("key")
                    .and_then(|k| df.col_index(&k.to_str_basic()))
                    .or_else(|| df.col_index("ID"));
                let rows: Vec<Vec<PyValue>> = preds
                    .into_iter()
                    .enumerate()
                    .map(|(ri, (pred, conf))| {
                        let id_val = key_idx
                            .and_then(|ki| df.rows[ri].get(ki).cloned())
                            .unwrap_or(PyValue::Int(ri as i64));
                        vec![id_val, pred, PyValue::Float(conf)]
                    })
                    .collect();
                Ok(make_dataframe_instance(
                    Rc::clone(&df_pred),
                    DfData {
                        columns: vec![
                            "ID".to_owned(),
                            "PREDICTION".to_owned(),
                            "CONFIDENCE".to_owned(),
                        ],
                        rows,
                        title: Some(format!("{class_name} Predictions")),
                    },
                ))
            }),
        );

        attrs.insert(
            "score".to_owned(),
            PyValue::native_fn(format!("{class_name}.score"), |vm, args, kwargs| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new(
                        "TypeError",
                        "expected classifier instance",
                    ));
                };
                let data_arg = args.get(1).or_else(|| kwargs.get("data")).ok_or_else(|| {
                    PyException::new("TypeError", "score() requires 'data' DataFrame")
                })?;
                let df = extract_df_data(data_arg)?;
                let features = kwargs
                    .get("features")
                    .or_else(|| args.get(2))
                    .filter(|v| !matches!(v, PyValue::None))
                    .map(|v| {
                        vm.to_iterable_vec(v)
                            .map(|items| items.into_iter().map(|x| x.to_str_basic()).collect())
                    })
                    .transpose()?;
                let drc = inst.borrow().native_data.clone().unwrap();
                let (preds, default_label) = {
                    let g = drc.borrow();
                    let state = g.downcast_ref::<TreeEnsembleState>().unwrap();
                    (state.predict_rows(&df, features)?, state.label_col.clone())
                };
                let label_col = kwargs
                    .get("label")
                    .or_else(|| kwargs.get("dependent_variable"))
                    .or_else(|| args.get(3))
                    .map(|v| v.to_str_basic())
                    .unwrap_or(default_label);
                let label_idx = df.col_index(&label_col).ok_or_else(|| {
                    PyException::new("KeyError", format!("Label column '{label_col}' not found"))
                })?;
                let mut correct = 0usize;
                let mut total = 0usize;
                for (ri, (pred, _)) in preds.iter().enumerate() {
                    let actual = df.rows[ri].get(label_idx).unwrap_or(&PyValue::None);
                    if matches!(actual, PyValue::None) {
                        continue;
                    }
                    total += 1;
                    if pred.py_eq(actual) {
                        correct += 1;
                    }
                }
                let acc = if total == 0 {
                    0.0
                } else {
                    ((correct as f64 / total as f64) * 10_000.0).round() / 10_000.0
                };
                Ok(PyValue::Float(acc))
            }),
        );

        attrs.insert(
            "feature_importances".to_owned(),
            PyValue::native_fn(
                format!("{class_name}.feature_importances"),
                move |_, args, _| {
                    let Some(PyValue::Instance(inst)) = args.first() else {
                        return Err(PyException::new(
                            "TypeError",
                            "expected classifier instance",
                        ));
                    };
                    let drc = inst.borrow().native_data.clone().unwrap();
                    let fi = {
                        let g = drc.borrow();
                        let state = g.downcast_ref::<TreeEnsembleState>().unwrap();
                        state.feature_importances_data()?
                    };
                    Ok(make_feature_importance_instance(Rc::clone(&df_fi), fi))
                },
            ),
        );

        attrs.insert(
            "__prop_feature_importances_".to_owned(),
            PyValue::native_fn(
                format!("{class_name}.feature_importances_"),
                move |_, args, _| {
                    let Some(PyValue::Instance(inst)) = args.first() else {
                        return Err(PyException::new(
                            "TypeError",
                            "expected classifier instance",
                        ));
                    };
                    let drc = inst.borrow().native_data.clone().unwrap();
                    let fi = {
                        let g = drc.borrow();
                        let state = g.downcast_ref::<TreeEnsembleState>().unwrap();
                        state.feature_importances_data()?
                    };
                    Ok(make_feature_importance_instance(Rc::clone(&df_fi_prop), fi))
                },
            ),
        );
    }
    cls
}

pub(crate) fn build_pal_trees_module() -> PyValue {
    let df_cls = make_dataframe_class();
    let rdt = make_tree_classifier_class("RDTClassifier", false, Rc::clone(&df_cls));
    let hgb = make_tree_classifier_class("HybridGradientBoostingClassifier", true, df_cls);
    let m = PyModule::new("hana_ml.algorithms.pal.trees");
    {
        let mut attrs = m.borrow_mut();
        attrs
            .attrs
            .insert("RDTClassifier".to_owned(), PyValue::Class(rdt));
        attrs.attrs.insert(
            "HybridGradientBoostingClassifier".to_owned(),
            PyValue::Class(hgb),
        );
    }
    PyValue::Module(m)
}

pub(crate) fn build_hana_ml_pal_pkg() -> PyValue {
    let m = PyModule::new("hana_ml.algorithms.pal");
    {
        let mut attrs = m.borrow_mut();
        attrs
            .attrs
            .insert("partition".to_owned(), build_pal_partition_module());
        attrs
            .attrs
            .insert("trees".to_owned(), build_pal_trees_module());
        attrs.attrs.insert(
            "unified_classification".to_owned(),
            build_pal_unified_classification_module(),
        );
        attrs
            .attrs
            .insert("preprocessing".to_owned(), build_pal_preprocessing_module());
        attrs
            .attrs
            .insert("utility".to_owned(), build_pal_utility_module());
    }
    PyValue::Module(m)
}

pub(crate) fn build_hana_ml_algorithms_pkg() -> PyValue {
    let m = PyModule::new("hana_ml.algorithms");
    m.borrow_mut()
        .attrs
        .insert("pal".to_owned(), build_hana_ml_pal_pkg());
    PyValue::Module(m)
}

// ==================== hana_ml.algorithms.pal.unified_classification ====================

pub(crate) fn build_pal_unified_classification_module() -> PyValue {
    let df_cls = make_dataframe_class();
    let cls = PyClass::new("UnifiedClassification", Vec::new());
    {
        let cls_new = Rc::clone(&cls);
        let df_pred = Rc::clone(&df_cls);
        let df_fi = Rc::clone(&df_cls);
        let df_fi_prop = Rc::clone(&df_cls);
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("UnifiedClassification.__new__", move |_, args, kwargs| {
                let func_name = args
                    .get(1)
                    .or_else(|| kwargs.get("func"))
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "RandomDecisionTree".to_owned());
                let lower = func_name.to_ascii_lowercase();
                let is_boosted = lower.contains("boost") || lower.contains("hgbt");
                let n_estimators = kwargs
                    .get("n_estimators")
                    .or_else(|| kwargs.get("iter_num"))
                    .and_then(PyValue::as_int)
                    .unwrap_or(5)
                    .clamp(1, 25) as usize;
                let max_depth = kwargs
                    .get("max_depth")
                    .and_then(PyValue::as_int)
                    .unwrap_or(4)
                    .clamp(1, 6) as usize;
                let learning_rate = kwargs
                    .get("learning_rate")
                    .and_then(PyValue::as_float)
                    .unwrap_or(0.35)
                    .clamp(0.01, 2.0);
                let random_seed = kwargs
                    .get("random_seed")
                    .or_else(|| kwargs.get("seed"))
                    .and_then(PyValue::as_int)
                    .unwrap_or(42) as u64;

                let state = TreeEnsembleState {
                    model_name: format!("UnifiedClassification({func_name})"),
                    is_boosted,
                    n_estimators,
                    max_depth,
                    learning_rate,
                    random_seed,
                    feature_names: Vec::new(),
                    cat_encodings: Vec::new(),
                    label_col: String::new(),
                    classes: Vec::new(),
                    trees: Vec::new(),
                    importances: Vec::new(),
                };
                let inst =
                    PyInstance::with_native(Rc::clone(&cls_new), Rc::new(RefCell::new(state)));
                if let PyValue::Instance(i) = &inst {
                    let mut b = i.borrow_mut();
                    b.attrs.insert("func".to_owned(), PyValue::Str(func_name));
                    b.attrs.insert(
                        "name".to_owned(),
                        PyValue::Str("UnifiedClassification".to_owned()),
                    );
                }
                Ok(inst)
            }),
        );

        attrs.insert(
            "fit".to_owned(),
            PyValue::native_fn("UnifiedClassification.fit", |vm, args, kwargs| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new(
                        "TypeError",
                        "expected UnifiedClassification instance",
                    ));
                };
                let data_arg = args.get(1).or_else(|| kwargs.get("data")).ok_or_else(|| {
                    PyException::new("TypeError", "fit() requires 'data' DataFrame")
                })?;
                let df = extract_df_data(data_arg)?;
                let key_col = kwargs
                    .get("key")
                    .or_else(|| args.get(2))
                    .filter(|v| !matches!(v, PyValue::None))
                    .map(|v| v.to_str_basic());
                let features = kwargs
                    .get("features")
                    .filter(|v| !matches!(v, PyValue::None))
                    .map(|v| {
                        vm.to_iterable_vec(v)
                            .map(|items| items.into_iter().map(|x| x.to_str_basic()).collect())
                    })
                    .transpose()?;
                let label_col = kwargs
                    .get("label")
                    .or_else(|| kwargs.get("dependent_variable"))
                    .map(|v| v.to_str_basic())
                    .or_else(|| {
                        df.columns
                            .iter()
                            .find(|c| c.eq_ignore_ascii_case("SURVIVED"))
                            .cloned()
                    })
                    .or_else(|| df.columns.last().cloned())
                    .ok_or_else(|| {
                        PyException::new("TypeError", "fit() requires 'label' column")
                    })?;

                let drc = inst.borrow().native_data.clone().unwrap();
                {
                    let mut g = drc.borrow_mut();
                    let state = g.downcast_mut::<TreeEnsembleState>().unwrap();
                    state.fit(&df, features, label_col, key_col.as_deref())?;
                }
                Ok(args[0].clone())
            }),
        );

        attrs.insert(
            "predict".to_owned(),
            PyValue::native_fn("UnifiedClassification.predict", move |vm, args, kwargs| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new(
                        "TypeError",
                        "expected UnifiedClassification instance",
                    ));
                };
                let data_arg = args.get(1).or_else(|| kwargs.get("data")).ok_or_else(|| {
                    PyException::new("TypeError", "predict() requires 'data' DataFrame")
                })?;
                let df = extract_df_data(data_arg)?;
                let features = kwargs
                    .get("features")
                    .filter(|v| !matches!(v, PyValue::None))
                    .map(|v| {
                        vm.to_iterable_vec(v)
                            .map(|items| items.into_iter().map(|x| x.to_str_basic()).collect())
                    })
                    .transpose()?;
                let drc = inst.borrow().native_data.clone().unwrap();
                let (preds, model_name) = {
                    let g = drc.borrow();
                    let state = g.downcast_ref::<TreeEnsembleState>().unwrap();
                    (state.predict_rows(&df, features)?, state.model_name.clone())
                };
                let key_name = kwargs
                    .get("key")
                    .or_else(|| args.get(2))
                    .filter(|v| !matches!(v, PyValue::None))
                    .map(|k| k.to_str_basic());
                let key_idx = key_name
                    .as_deref()
                    .and_then(|k| df.col_index(k))
                    .or_else(|| df.col_index("PASSENGER_ID"))
                    .or_else(|| df.col_index("ID"));
                let out_key_col = key_idx
                    .map(|ki| df.columns[ki].clone())
                    .unwrap_or_else(|| "ID".to_owned());

                let rows: Vec<Vec<PyValue>> = preds
                    .into_iter()
                    .enumerate()
                    .map(|(ri, (pred, conf))| {
                        let id_val = key_idx
                            .and_then(|ki| df.rows[ri].get(ki).cloned())
                            .unwrap_or(PyValue::Int(ri as i64));
                        vec![id_val, pred.clone(), pred, PyValue::Float(conf)]
                    })
                    .collect();
                Ok(make_dataframe_instance(
                    Rc::clone(&df_pred),
                    DfData {
                        columns: vec![
                            out_key_col,
                            "SCORE".to_owned(),
                            "PREDICTION".to_owned(),
                            "CONFIDENCE".to_owned(),
                        ],
                        rows,
                        title: Some(format!("{model_name} Predictions")),
                    },
                ))
            }),
        );

        attrs.insert(
            "score".to_owned(),
            PyValue::native_fn("UnifiedClassification.score", |vm, args, kwargs| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new(
                        "TypeError",
                        "expected UnifiedClassification instance",
                    ));
                };
                let data_arg = args.get(1).or_else(|| kwargs.get("data")).ok_or_else(|| {
                    PyException::new("TypeError", "score() requires 'data' DataFrame")
                })?;
                let df = extract_df_data(data_arg)?;
                let features = kwargs
                    .get("features")
                    .filter(|v| !matches!(v, PyValue::None))
                    .map(|v| {
                        vm.to_iterable_vec(v)
                            .map(|items| items.into_iter().map(|x| x.to_str_basic()).collect())
                    })
                    .transpose()?;
                let drc = inst.borrow().native_data.clone().unwrap();
                let (preds, default_label) = {
                    let g = drc.borrow();
                    let state = g.downcast_ref::<TreeEnsembleState>().unwrap();
                    (state.predict_rows(&df, features)?, state.label_col.clone())
                };
                let label_col = kwargs
                    .get("label")
                    .or_else(|| kwargs.get("dependent_variable"))
                    .map(|v| v.to_str_basic())
                    .unwrap_or(default_label);
                let label_idx = df.col_index(&label_col).ok_or_else(|| {
                    PyException::new("KeyError", format!("Label column '{label_col}' not found"))
                })?;
                let mut correct = 0usize;
                let mut total = 0usize;
                for (ri, (pred, _)) in preds.iter().enumerate() {
                    let actual = df.rows[ri].get(label_idx).unwrap_or(&PyValue::None);
                    if matches!(actual, PyValue::None) {
                        continue;
                    }
                    total += 1;
                    if pred.py_eq(actual) {
                        correct += 1;
                    }
                }
                let acc = if total == 0 {
                    0.0
                } else {
                    ((correct as f64 / total as f64) * 10_000.0).round() / 10_000.0
                };
                Ok(PyValue::Float(acc))
            }),
        );

        let fi_fn = PyValue::native_fn(
            "UnifiedClassification.get_feature_importances",
            move |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new(
                        "TypeError",
                        "expected UnifiedClassification instance",
                    ));
                };
                let drc = inst.borrow().native_data.clone().unwrap();
                let fi = {
                    let g = drc.borrow();
                    let state = g.downcast_ref::<TreeEnsembleState>().unwrap();
                    state.feature_importances_data()?
                };
                Ok(make_feature_importance_instance(Rc::clone(&df_fi), fi))
            },
        );
        attrs.insert("get_feature_importances".to_owned(), fi_fn.clone());
        attrs.insert("feature_importances".to_owned(), fi_fn);

        let fi_prop_fn =
            PyValue::native_fn("UnifiedClassification.importance_", move |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new(
                        "TypeError",
                        "expected UnifiedClassification instance",
                    ));
                };
                let drc = inst.borrow().native_data.clone().unwrap();
                let fi = {
                    let g = drc.borrow();
                    let state = g.downcast_ref::<TreeEnsembleState>().unwrap();
                    state.feature_importances_data()?
                };
                Ok(make_feature_importance_instance(Rc::clone(&df_fi_prop), fi))
            });
        attrs.insert("__prop_importance_".to_owned(), fi_prop_fn.clone());
        attrs.insert("__prop_feature_importances_".to_owned(), fi_prop_fn);
    }

    let m = PyModule::new("hana_ml.algorithms.pal.unified_classification");
    m.borrow_mut()
        .attrs
        .insert("UnifiedClassification".to_owned(), PyValue::Class(cls));
    PyValue::Module(m)
}

// ==================== hana_ml.algorithms.pal.preprocessing (Imputer) ====================

#[derive(Clone)]
struct ImputerState {
    strategy: String,
    fill_values: BTreeMap<String, PyValue>,
}

impl ImputerState {
    fn fit_df(&mut self, df: &DfData) {
        self.fill_values.clear();
        for (ci, col) in df.columns.iter().enumerate() {
            let non_nulls: Vec<PyValue> = df
                .rows
                .iter()
                .filter_map(|r| r.get(ci))
                .filter(|v| !matches!(v, PyValue::None))
                .cloned()
                .collect();
            if non_nulls.is_empty() {
                continue;
            }
            let nums: Vec<f64> = non_nulls.iter().filter_map(PyValue::as_float).collect();
            let fill = if !nums.is_empty()
                && !matches!(non_nulls.first(), Some(PyValue::Bool(_) | PyValue::Str(_)))
            {
                let mut sorted = nums.clone();
                sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
                let val = match self.strategy.as_str() {
                    "median" => {
                        let mid = sorted.len() / 2;
                        if sorted.len() % 2 == 1 {
                            sorted[mid]
                        } else {
                            (sorted[mid - 1] + sorted[mid]) / 2.0
                        }
                    }
                    _ => nums.iter().sum::<f64>() / nums.len() as f64,
                };
                PyValue::Float((val * 10_000.0).round() / 10_000.0)
            } else {
                // Most frequent value
                let mut counts: Vec<(PyValue, usize)> = Vec::new();
                for v in non_nulls {
                    if let Some((_, c)) = counts.iter_mut().find(|(k, _)| k.py_eq(&v)) {
                        *c += 1;
                    } else {
                        counts.push((v, 1));
                    }
                }
                counts.sort_by_key(|a| std::cmp::Reverse(a.1));
                counts
                    .into_iter()
                    .next()
                    .map(|(v, _)| v)
                    .unwrap_or(PyValue::None)
            };
            self.fill_values.insert(col.to_ascii_uppercase(), fill);
        }
    }

    fn transform_df(&self, df: &DfData) -> DfData {
        if self.strategy == "delete" {
            let rows = df
                .rows
                .iter()
                .filter(|r| !r.iter().any(|v| matches!(v, PyValue::None)))
                .cloned()
                .collect();
            return DfData {
                columns: df.columns.clone(),
                rows,
                title: df.title.clone(),
            };
        }
        let mut rows = df.rows.clone();
        for row in &mut rows {
            for (ci, col) in df.columns.iter().enumerate() {
                if ci < row.len()
                    && matches!(row[ci], PyValue::None)
                    && let Some(val) = self.fill_values.get(&col.to_ascii_uppercase())
                {
                    row[ci] = val.clone();
                }
            }
        }
        DfData {
            columns: df.columns.clone(),
            rows,
            title: df.title.clone(),
        }
    }
}

pub(crate) fn build_pal_preprocessing_module() -> PyValue {
    let df_cls = make_dataframe_class();
    let cls = PyClass::new("Imputer", Vec::new());
    {
        let cls_new = Rc::clone(&cls);
        let df_tr = Rc::clone(&df_cls);
        let df_ft = Rc::clone(&df_cls);
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("Imputer.__new__", move |_, args, kwargs| {
                let strategy = args
                    .get(1)
                    .or_else(|| kwargs.get("strategy"))
                    .map(|v| v.to_str_basic().to_ascii_lowercase())
                    .unwrap_or_else(|| "mean".to_owned());
                Ok(PyInstance::with_native(
                    Rc::clone(&cls_new),
                    Rc::new(RefCell::new(ImputerState {
                        strategy,
                        fill_values: BTreeMap::new(),
                    })),
                ))
            }),
        );

        attrs.insert(
            "fit".to_owned(),
            PyValue::native_fn("Imputer.fit", |_, args, kwargs| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected Imputer"));
                };
                let data_arg = args.get(1).or_else(|| kwargs.get("data")).ok_or_else(|| {
                    PyException::new("TypeError", "Imputer.fit() requires 'data'")
                })?;
                let df = extract_df_data(data_arg)?;
                let drc = inst.borrow().native_data.clone().unwrap();
                drc.borrow_mut()
                    .downcast_mut::<ImputerState>()
                    .unwrap()
                    .fit_df(&df);
                Ok(args[0].clone())
            }),
        );

        attrs.insert(
            "transform".to_owned(),
            PyValue::native_fn("Imputer.transform", move |_, args, kwargs| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected Imputer"));
                };
                let data_arg = args.get(1).or_else(|| kwargs.get("data")).ok_or_else(|| {
                    PyException::new("TypeError", "Imputer.transform() requires 'data'")
                })?;
                let df = extract_df_data(data_arg)?;
                let drc = inst.borrow().native_data.clone().unwrap();
                let out = drc
                    .borrow()
                    .downcast_ref::<ImputerState>()
                    .unwrap()
                    .transform_df(&df);
                Ok(make_dataframe_instance(Rc::clone(&df_tr), out))
            }),
        );

        attrs.insert(
            "fit_transform".to_owned(),
            PyValue::native_fn("Imputer.fit_transform", move |_, args, kwargs| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected Imputer"));
                };
                let data_arg = args.get(1).or_else(|| kwargs.get("data")).ok_or_else(|| {
                    PyException::new("TypeError", "Imputer.fit_transform() requires 'data'")
                })?;
                let df = extract_df_data(data_arg)?;
                let drc = inst.borrow().native_data.clone().unwrap();
                let mut g = drc.borrow_mut();
                let st = g.downcast_mut::<ImputerState>().unwrap();
                st.fit_df(&df);
                let out = st.transform_df(&df);
                Ok(make_dataframe_instance(Rc::clone(&df_ft), out))
            }),
        );
    }

    let m = PyModule::new("hana_ml.algorithms.pal.preprocessing");
    m.borrow_mut()
        .attrs
        .insert("Imputer".to_owned(), PyValue::Class(cls));
    PyValue::Module(m)
}

// ==================== hana_ml.algorithms.pal.utility (Settings) ====================

pub(crate) fn build_pal_utility_module() -> PyValue {
    let cls = PyClass::new("Settings", Vec::new());
    {
        let mut attrs = cls.attrs.borrow_mut();
        attrs.insert(
            "set_log_level".to_owned(),
            PyValue::native_fn("Settings.set_log_level", |_, _, _| Ok(PyValue::None)),
        );
        attrs.insert(
            "enable_sql_trace".to_owned(),
            PyValue::native_fn("Settings.enable_sql_trace", |_, _, _| Ok(PyValue::None)),
        );
        attrs.insert(
            "disable_sql_trace".to_owned(),
            PyValue::native_fn("Settings.disable_sql_trace", |_, _, _| Ok(PyValue::None)),
        );
        attrs.insert(
            "get_settings".to_owned(),
            PyValue::native_fn("Settings.get_settings", |_, _, _| {
                Ok(PyValue::dict(vec![
                    (
                        PyValue::Str("engine".to_owned()),
                        PyValue::Str("SAP HANA Cloud PAL Educational Sandbox".to_owned()),
                    ),
                    (PyValue::Str("sql_trace".to_owned()), PyValue::Bool(false)),
                ]))
            }),
        );
    }
    let m = PyModule::new("hana_ml.algorithms.pal.utility");
    m.borrow_mut()
        .attrs
        .insert("Settings".to_owned(), PyValue::Class(cls));
    PyValue::Module(m)
}

// ==================== hana_ml.visualizers.eda (EDAVisualizer) ====================

pub(crate) fn build_hana_ml_eda_module() -> PyValue {
    let cls = PyClass::new("EDAVisualizer", Vec::new());
    {
        let cls_new = Rc::clone(&cls);
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("EDAVisualizer.__new__", move |_, _, _| {
                Ok(PyInstance::instantiate(Rc::clone(&cls_new)))
            }),
        );

        attrs.insert(
            "distribution_plot".to_owned(),
            PyValue::native_fn("EDAVisualizer.distribution_plot", |vm, args, kwargs| {
                let data_arg = args.get(1).or_else(|| kwargs.get("data")).ok_or_else(|| {
                    PyException::new("TypeError", "distribution_plot() requires 'data'")
                })?;
                let df = extract_df_data(data_arg)?;
                let col = args
                    .get(2)
                    .or_else(|| kwargs.get("column"))
                    .map(|v| v.to_str_basic())
                    .or_else(|| df.columns.first().cloned())
                    .ok_or_else(|| {
                        PyException::new("TypeError", "distribution_plot() requires 'column'")
                    })?;
                let ci = df
                    .col_index(&col)
                    .ok_or_else(|| PyException::new("KeyError", format!("'{col}'")))?;
                let bins = kwargs
                    .get("bins")
                    .or_else(|| args.get(3))
                    .and_then(PyValue::as_int)
                    .unwrap_or(5)
                    .clamp(2, 20) as usize;

                let nums: Vec<f64> = df
                    .rows
                    .iter()
                    .filter_map(|r| r.get(ci).and_then(PyValue::as_float))
                    .collect();

                let series: Vec<NotebookChartSeries> = if !nums.is_empty() {
                    let min_v = nums.iter().copied().fold(f64::INFINITY, f64::min);
                    let max_v = nums.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                    let span = (max_v - min_v).max(1e-6);
                    let mut counts = vec![0usize; bins];
                    for &x in &nums {
                        let b = (((x - min_v) / span) * (bins as f64)).floor() as usize;
                        counts[b.min(bins - 1)] += 1;
                    }
                    (0..bins)
                        .map(|b| {
                            let lo = min_v + (b as f64) * span / (bins as f64);
                            let hi = min_v + ((b + 1) as f64) * span / (bins as f64);
                            NotebookChartSeries {
                                label: format!("{lo:.1}-{hi:.1}"),
                                value: counts[b] as f64,
                            }
                        })
                        .collect()
                } else {
                    let mut counts: Vec<(String, usize)> = Vec::new();
                    for r in &df.rows {
                        let label = r
                            .get(ci)
                            .map(|v| v.to_str_basic())
                            .unwrap_or_else(|| "NULL".to_owned());
                        if let Some((_, c)) = counts.iter_mut().find(|(k, _)| k == &label) {
                            *c += 1;
                        } else {
                            counts.push((label, 1));
                        }
                    }
                    counts
                        .into_iter()
                        .map(|(label, c)| NotebookChartSeries {
                            label,
                            value: c as f64,
                        })
                        .collect()
                };

                let title = kwargs
                    .get("title")
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| format!("Distribution of {col}"));
                let chart = NotebookChartOutput {
                    title,
                    kind: "bar".to_owned(),
                    x_label: Some(col),
                    y_label: Some("Count".to_owned()),
                    series,
                };
                vm.pending_charts.push(chart.clone());
                Ok(make_chart_spec_instance(chart))
            }),
        );

        attrs.insert(
            "correlation_plot".to_owned(),
            PyValue::native_fn("EDAVisualizer.correlation_plot", |vm, args, kwargs| {
                let data_arg = args.get(1).or_else(|| kwargs.get("data")).ok_or_else(|| {
                    PyException::new("TypeError", "correlation_plot() requires 'data'")
                })?;
                let df = extract_df_data(data_arg)?;
                let mut num_cols: Vec<(String, Vec<f64>)> = Vec::new();
                for (ci, col) in df.columns.iter().enumerate() {
                    let vals: Vec<f64> = df
                        .rows
                        .iter()
                        .map(|r| r.get(ci).and_then(PyValue::as_float).unwrap_or(0.0))
                        .collect();
                    if df
                        .rows
                        .iter()
                        .any(|r| r.get(ci).and_then(PyValue::as_float).is_some())
                    {
                        num_cols.push((col.clone(), vals));
                    }
                }
                let mut series = Vec::new();
                if num_cols.len() >= 2 {
                    let (ref base_name, ref base_vals) = num_cols[0];
                    for (other_name, other_vals) in num_cols.iter().skip(1) {
                        let r = pearson_corr(base_vals, other_vals);
                        series.push(NotebookChartSeries {
                            label: format!("{base_name} vs {other_name}"),
                            value: (r * 1000.0).round() / 1000.0,
                        });
                    }
                }
                let title = kwargs
                    .get("title")
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "Feature Correlation Plot".to_owned());
                let chart = NotebookChartOutput {
                    title,
                    kind: "bar".to_owned(),
                    x_label: Some("Feature Pair".to_owned()),
                    y_label: Some("Pearson r".to_owned()),
                    series,
                };
                vm.pending_charts.push(chart.clone());
                Ok(make_chart_spec_instance(chart))
            }),
        );

        attrs.insert(
            "box_plot".to_owned(),
            PyValue::native_fn("EDAVisualizer.box_plot", |vm, args, kwargs| {
                let data_arg = args
                    .get(1)
                    .or_else(|| kwargs.get("data"))
                    .ok_or_else(|| PyException::new("TypeError", "box_plot() requires 'data'"))?;
                let df = extract_df_data(data_arg)?;
                let col = args
                    .get(2)
                    .or_else(|| kwargs.get("column"))
                    .map(|v| v.to_str_basic())
                    .or_else(|| df.columns.first().cloned())
                    .ok_or_else(|| PyException::new("TypeError", "box_plot() requires 'column'"))?;
                let ci = df
                    .col_index(&col)
                    .ok_or_else(|| PyException::new("KeyError", format!("'{col}'")))?;
                let mut nums: Vec<f64> = df
                    .rows
                    .iter()
                    .filter_map(|r| r.get(ci).and_then(PyValue::as_float))
                    .collect();
                nums.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
                let series = if nums.is_empty() {
                    Vec::new()
                } else {
                    let q = |p: f64| -> f64 {
                        let idx = ((nums.len() - 1) as f64 * p).round() as usize;
                        (nums[idx] * 1000.0).round() / 1000.0
                    };
                    vec![
                        NotebookChartSeries {
                            label: "Min".to_owned(),
                            value: q(0.0),
                        },
                        NotebookChartSeries {
                            label: "Q1".to_owned(),
                            value: q(0.25),
                        },
                        NotebookChartSeries {
                            label: "Median".to_owned(),
                            value: q(0.5),
                        },
                        NotebookChartSeries {
                            label: "Q3".to_owned(),
                            value: q(0.75),
                        },
                        NotebookChartSeries {
                            label: "Max".to_owned(),
                            value: q(1.0),
                        },
                    ]
                };
                let title = kwargs
                    .get("title")
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| format!("Box Plot of {col}"));
                let chart = NotebookChartOutput {
                    title,
                    kind: "bar".to_owned(),
                    x_label: Some("Quartile".to_owned()),
                    y_label: Some(col),
                    series,
                };
                vm.pending_charts.push(chart.clone());
                Ok(make_chart_spec_instance(chart))
            }),
        );
    }

    let m = PyModule::new("hana_ml.visualizers.eda");
    m.borrow_mut()
        .attrs
        .insert("EDAVisualizer".to_owned(), PyValue::Class(cls));
    PyValue::Module(m)
}

fn pearson_corr(xs: &[f64], ys: &[f64]) -> f64 {
    let n = xs.len().min(ys.len());
    if n < 2 {
        return 0.0;
    }
    let mx = xs[..n].iter().sum::<f64>() / n as f64;
    let my = ys[..n].iter().sum::<f64>() / n as f64;
    let mut num = 0.0;
    let mut dx = 0.0;
    let mut dy = 0.0;
    for i in 0..n {
        let a = xs[i] - mx;
        let b = ys[i] - my;
        num += a * b;
        dx += a * a;
        dy += b * b;
    }
    let denom = (dx * dy).sqrt();
    if denom <= 1e-12 { 0.0 } else { num / denom }
}

// ==================== hana_ml.visualizers.model_debriefing ====================

pub(crate) fn build_hana_ml_model_debriefing_module() -> PyValue {
    let cls = PyClass::new("TreeModelDebriefing", Vec::new());
    {
        let mut attrs = cls.attrs.borrow_mut();
        let debrief_fn =
            PyValue::native_fn("TreeModelDebriefing.tree_debrief", |vm, args, kwargs| {
                let model_arg = args
                    .iter()
                    .find(|a| matches!(a, PyValue::Instance(i) if i.borrow().native_data.is_some()))
                    .or_else(|| kwargs.get("model"))
                    .cloned();
                let summary = if let Some(PyValue::Instance(inst)) = model_arg
                    && let Some(rc) = inst.borrow().native_data.clone()
                    && let Some(state) = rc.borrow().downcast_ref::<TreeEnsembleState>()
                {
                    let fi = state.feature_importances_data()?;
                    vm.pending_charts.push(fi.chart.clone());
                    format!(
                        "TreeModelDebriefing for {} (trees={}, max_depth={}):\n{}",
                        state.model_name,
                        state.trees.len(),
                        state.max_depth,
                        fi.table.format_table()
                    )
                } else {
                    "TreeModelDebriefing: SAP HANA Cloud PAL tree model summary".to_owned()
                };
                vm.console.push(ConsoleLevel::Info, summary.clone());
                Ok(PyValue::Str(summary))
            });
        attrs.insert("tree_debrief".to_owned(), debrief_fn.clone());
        attrs.insert("tree_debrief_with_dot".to_owned(), debrief_fn.clone());
        attrs.insert("plot_tree".to_owned(), debrief_fn);
    }

    let m = PyModule::new("hana_ml.visualizers.model_debriefing");
    m.borrow_mut()
        .attrs
        .insert("TreeModelDebriefing".to_owned(), PyValue::Class(cls));
    PyValue::Module(m)
}

// ==================== hana_ml.model_storage (ModelStorage) ====================

pub(crate) fn build_hana_ml_model_storage_module() -> PyValue {
    let df_cls = make_dataframe_class();
    let cls = PyClass::new("ModelStorage", Vec::new());
    {
        let cls_new = Rc::clone(&cls);
        let df_list = Rc::clone(&df_cls);
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("ModelStorage.__new__", move |_, args, kwargs| {
                let cc = args
                    .get(1)
                    .or_else(|| kwargs.get("connection_context"))
                    .cloned()
                    .unwrap_or(PyValue::None);
                let schema = args
                    .get(2)
                    .or_else(|| kwargs.get("schema"))
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "TITANIC".to_owned());
                let inst = PyInstance::instantiate(Rc::clone(&cls_new));
                if let PyValue::Instance(i) = &inst {
                    let mut b = i.borrow_mut();
                    b.attrs.insert("connection_context".to_owned(), cc);
                    b.attrs.insert("schema".to_owned(), PyValue::Str(schema));
                }
                Ok(inst)
            }),
        );

        attrs.insert(
            "save_model".to_owned(),
            PyValue::native_fn("ModelStorage.save_model", |vm, args, kwargs| {
                let model = args
                    .get(1)
                    .or_else(|| kwargs.get("model"))
                    .cloned()
                    .ok_or_else(|| {
                        PyException::new("TypeError", "save_model() requires 'model'")
                    })?;
                let if_exists = kwargs
                    .get("if_exists")
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "upgrade".to_owned());
                let model_name = vm
                    .get_attr(&model, "name")
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|_| model.type_name());
                let max_ver = vm
                    .model_registry
                    .keys()
                    .filter(|(n, _)| n == &model_name)
                    .map(|(_, v)| *v)
                    .max()
                    .unwrap_or(0);
                let version = if if_exists.eq_ignore_ascii_case("replace") && max_ver > 0 {
                    max_ver
                } else {
                    max_ver + 1
                };
                let _ = vm.set_attr(&model, "version", PyValue::Int(version));
                let cls_name = model.type_name();
                vm.model_registry
                    .insert((model_name, version), (model, cls_name));
                Ok(PyValue::None)
            }),
        );

        attrs.insert(
            "list_models".to_owned(),
            PyValue::native_fn("ModelStorage.list_models", move |vm, args, kwargs| {
                let name_filter = args
                    .get(1)
                    .or_else(|| kwargs.get("name"))
                    .filter(|v| !matches!(v, PyValue::None))
                    .map(|v| v.to_str_basic());
                let version_filter = args
                    .get(2)
                    .or_else(|| kwargs.get("version"))
                    .and_then(PyValue::as_int);

                let mut rows = Vec::new();
                for ((name, ver), (_, cls_name)) in &vm.model_registry {
                    if let Some(ref nf) = name_filter
                        && name != nf
                    {
                        continue;
                    }
                    if let Some(vf) = version_filter
                        && *ver != vf
                    {
                        continue;
                    }
                    rows.push(vec![
                        PyValue::Str(name.clone()),
                        PyValue::Int(*ver),
                        PyValue::Str("PAL".to_owned()),
                        PyValue::Str(cls_name.clone()),
                        PyValue::Str("2027-01-01 12:00:00".to_owned()),
                    ]);
                }
                Ok(make_dataframe_instance(
                    Rc::clone(&df_list),
                    DfData {
                        columns: vec![
                            "NAME".to_owned(),
                            "VERSION".to_owned(),
                            "LIBRARY".to_owned(),
                            "CLASS".to_owned(),
                            "TIMESTAMP".to_owned(),
                        ],
                        rows,
                        title: Some("SAP HANA Cloud ModelStorage".to_owned()),
                    },
                ))
            }),
        );

        attrs.insert(
            "load_model".to_owned(),
            PyValue::native_fn("ModelStorage.load_model", |vm, args, kwargs| {
                let name = args
                    .get(1)
                    .or_else(|| kwargs.get("name"))
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| PyException::new("TypeError", "load_model() requires 'name'"))?;
                let version = args
                    .get(2)
                    .or_else(|| kwargs.get("version"))
                    .and_then(PyValue::as_int);

                let target_ver = match version {
                    Some(v) => v,
                    None => vm
                        .model_registry
                        .keys()
                        .filter(|(n, _)| n == &name)
                        .map(|(_, v)| *v)
                        .max()
                        .ok_or_else(|| {
                            PyException::new(
                                "KeyError",
                                format!("Model '{name}' not found in ModelStorage"),
                            )
                        })?,
                };
                vm.model_registry
                    .get(&(name.clone(), target_ver))
                    .map(|(m, _)| m.clone())
                    .ok_or_else(|| {
                        PyException::new(
                            "KeyError",
                            format!(
                                "Model '{name}' version {target_ver} not found in ModelStorage"
                            ),
                        )
                    })
            }),
        );

        attrs.insert(
            "delete_model".to_owned(),
            PyValue::native_fn("ModelStorage.delete_model", |vm, args, kwargs| {
                let name = args
                    .get(1)
                    .or_else(|| kwargs.get("name"))
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| {
                        PyException::new("TypeError", "delete_model() requires 'name'")
                    })?;
                let version = args
                    .get(2)
                    .or_else(|| kwargs.get("version"))
                    .and_then(PyValue::as_int);
                if let Some(v) = version {
                    vm.model_registry.remove(&(name, v));
                } else {
                    vm.model_registry.retain(|(n, _), _| n != &name);
                }
                Ok(PyValue::None)
            }),
        );
    }

    let m = PyModule::new("hana_ml.model_storage");
    m.borrow_mut()
        .attrs
        .insert("ModelStorage".to_owned(), PyValue::Class(cls));
    PyValue::Module(m)
}

// Keep unused dict_set import warning-free if not used directly here
#[allow(dead_code)]
fn _ensure_dict_set_used(entries: &mut Vec<(PyValue, PyValue)>, k: PyValue, v: PyValue) {
    dict_set(entries, k, v);
}
