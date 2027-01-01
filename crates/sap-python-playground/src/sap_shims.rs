//! Built-in SAP educational mock shims for pure-Rust offline WASM execution:
//! - `hdbcli` / `hdbcli.dbapi`
//! - `hana_ml` / `hana_ml.dataframe`
//! - `gen_ai_hub` (`gen_ai_hub.proxy.native.openai`, `gen_ai_hub.proxy.langchain.openai`)
//! - `ai_core_sdk` / `ai_core_sdk.ai_core_v2_client`
//! - `cfenv`
//! - `sap.cf_logging` / `sap.cf_logging.cf_logging`
//! - `requests` (dispatches via `VirtualMeshHandler`)

use crate::hana_sql::{HanaDatabase, SqlValue};
use crate::value::{PyClass, PyException, PyInstance, PyModule, PyValue, dict_get, dict_set};
use crate::vm::Vm;
use sap_playground_core::{
    ConsoleLevel, VirtualHttpRequest, VirtualHttpResponse, deterministic_embedding,
};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

pub fn load_sap_shim_module(vm: &Vm<'_>, name: &str) -> Option<PyValue> {
    match name {
        "hdbcli" => Some(build_hdbcli_root(Rc::clone(&vm.hana))),
        "hdbcli.dbapi" => Some(build_hdbcli_dbapi(Rc::clone(&vm.hana))),
        "hana_ml" => Some(build_hana_ml_root(Rc::clone(&vm.hana))),
        "hana_ml.dataframe" => Some(build_hana_ml_dataframe(Rc::clone(&vm.hana))),
        "gen_ai_hub" => Some(build_gen_ai_hub_root()),
        "gen_ai_hub.proxy" => Some(build_gen_ai_hub_proxy()),
        "gen_ai_hub.proxy.native" => Some(build_gen_ai_hub_proxy_native()),
        "gen_ai_hub.proxy.native.openai" => Some(build_gen_ai_hub_native_openai()),
        "gen_ai_hub.proxy.langchain" => Some(build_gen_ai_hub_proxy_langchain()),
        "gen_ai_hub.proxy.langchain.openai" => Some(build_gen_ai_hub_langchain_openai()),
        "ai_core_sdk" => Some(build_ai_core_sdk_root()),
        "ai_core_sdk.ai_core_v2_client" => Some(build_ai_core_v2_client_module()),
        "cfenv" => Some(build_cfenv_module(Rc::clone(&vm.env_vars))),
        "sap" => Some(build_sap_root()),
        "sap.cf_logging" => Some(build_sap_cf_logging_pkg()),
        "sap.cf_logging.cf_logging" => Some(build_sap_cf_logging_mod()),
        "requests" => Some(build_requests_module()),
        _ => None,
    }
}

// ==================== hdbcli / hdbcli.dbapi ====================

struct CursorState {
    db: Rc<RefCell<HanaDatabase>>,
    columns: Vec<String>,
    rows: Vec<Vec<SqlValue>>,
    pos: usize,
    rowcount: i64,
    closed: bool,
}

fn make_cursor_class() -> Rc<PyClass> {
    let cls = PyClass::new("Cursor", Vec::new());
    {
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "execute".to_owned(),
            PyValue::native_fn("Cursor.execute", |vm, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected Cursor instance"));
                };
                let Some(PyValue::Str(sql)) = args.get(1) else {
                    return Err(PyException::new(
                        "TypeError",
                        "Cursor.execute() requires SQL string",
                    ));
                };
                let mut params: Vec<SqlValue> = Vec::new();
                if let Some(p_arg) = args.get(2)
                    && !matches!(p_arg, PyValue::None)
                {
                    for item in vm.to_iterable_vec(p_arg)? {
                        params.push(item.to_sql());
                    }
                }
                let data_rc = inst.borrow().native_data.clone().unwrap();
                let mut guard = data_rc.borrow_mut();
                let state = guard.downcast_mut::<CursorState>().unwrap();
                if state.closed {
                    return Err(PyException::new("RuntimeError", "Cursor is closed"));
                }
                let result = state
                    .db
                    .borrow_mut()
                    .execute(sql, &params)
                    .map_err(|e| PyException::new("RuntimeError", e))?;
                state.columns = result.columns.clone();
                state.rows = result.rows;
                state.pos = 0;
                state.rowcount = result.rowcount;
                let desc = build_cursor_description(&state.columns);
                let rowcount = state.rowcount;
                drop(guard);

                let mut ib = inst.borrow_mut();
                ib.attrs.insert("description".to_owned(), desc);
                ib.attrs
                    .insert("rowcount".to_owned(), PyValue::Int(rowcount));
                Ok(PyValue::Bool(true))
            }),
        );

        attrs.insert(
            "executemany".to_owned(),
            PyValue::native_fn("Cursor.executemany", |vm, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected Cursor instance"));
                };
                let Some(PyValue::Str(sql)) = args.get(1) else {
                    return Err(PyException::new(
                        "TypeError",
                        "Cursor.executemany() requires SQL string",
                    ));
                };
                let seq = args.get(2).ok_or_else(|| {
                    PyException::new("TypeError", "executemany() requires parameter sequence")
                })?;
                let rows_params = vm.to_iterable_vec(seq)?;
                let data_rc = inst.borrow().native_data.clone().unwrap();
                let mut total = 0i64;
                for row_p in rows_params {
                    let params: Vec<SqlValue> = vm
                        .to_iterable_vec(&row_p)?
                        .into_iter()
                        .map(|v| v.to_sql())
                        .collect();
                    let mut guard = data_rc.borrow_mut();
                    let state = guard.downcast_mut::<CursorState>().unwrap();
                    let res = state
                        .db
                        .borrow_mut()
                        .execute(sql, &params)
                        .map_err(|e| PyException::new("RuntimeError", e))?;
                    total += res.rowcount;
                }
                inst.borrow_mut()
                    .attrs
                    .insert("rowcount".to_owned(), PyValue::Int(total));
                Ok(PyValue::Bool(true))
            }),
        );

        attrs.insert(
            "fetchall".to_owned(),
            PyValue::native_fn("Cursor.fetchall", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected Cursor instance"));
                };
                let data_rc = inst.borrow().native_data.clone().unwrap();
                let mut guard = data_rc.borrow_mut();
                let state = guard.downcast_mut::<CursorState>().unwrap();
                let remaining = &state.rows[state.pos..];
                let out: Vec<PyValue> = remaining
                    .iter()
                    .map(|r| PyValue::Tuple(r.iter().map(PyValue::from_sql).collect()))
                    .collect();
                state.pos = state.rows.len();
                Ok(PyValue::list(out))
            }),
        );

        attrs.insert(
            "fetchone".to_owned(),
            PyValue::native_fn("Cursor.fetchone", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected Cursor instance"));
                };
                let data_rc = inst.borrow().native_data.clone().unwrap();
                let mut guard = data_rc.borrow_mut();
                let state = guard.downcast_mut::<CursorState>().unwrap();
                if state.pos < state.rows.len() {
                    let row = &state.rows[state.pos];
                    state.pos += 1;
                    Ok(PyValue::Tuple(row.iter().map(PyValue::from_sql).collect()))
                } else {
                    Ok(PyValue::None)
                }
            }),
        );

        attrs.insert(
            "fetchmany".to_owned(),
            PyValue::native_fn("Cursor.fetchmany", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected Cursor instance"));
                };
                let size = args.get(1).and_then(|v| v.as_int()).unwrap_or(1).max(0) as usize;
                let data_rc = inst.borrow().native_data.clone().unwrap();
                let mut guard = data_rc.borrow_mut();
                let state = guard.downcast_mut::<CursorState>().unwrap();
                let end = (state.pos + size).min(state.rows.len());
                let out: Vec<PyValue> = state.rows[state.pos..end]
                    .iter()
                    .map(|r| PyValue::Tuple(r.iter().map(PyValue::from_sql).collect()))
                    .collect();
                state.pos = end;
                Ok(PyValue::list(out))
            }),
        );

        attrs.insert(
            "close".to_owned(),
            PyValue::native_fn("Cursor.close", |_, args, _| {
                if let Some(PyValue::Instance(inst)) = args.first()
                    && let Some(data_rc) = inst.borrow().native_data.clone()
                    && let Some(state) = data_rc.borrow_mut().downcast_mut::<CursorState>()
                {
                    state.closed = true;
                }
                Ok(PyValue::None)
            }),
        );

        attrs.insert(
            "__iter__".to_owned(),
            PyValue::native_fn("Cursor.__iter__", |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Ok(PyValue::list(Vec::new()));
                };
                let data_rc = inst.borrow().native_data.clone().unwrap();
                let mut guard = data_rc.borrow_mut();
                let state = guard.downcast_mut::<CursorState>().unwrap();
                let out: Vec<PyValue> = state.rows[state.pos..]
                    .iter()
                    .map(|r| PyValue::Tuple(r.iter().map(PyValue::from_sql).collect()))
                    .collect();
                state.pos = state.rows.len();
                Ok(PyValue::list(out))
            }),
        );

        attrs.insert(
            "__enter__".to_owned(),
            PyValue::native_fn("Cursor.__enter__", |_, args, _| {
                Ok(args.into_iter().next().unwrap_or(PyValue::None))
            }),
        );
        attrs.insert(
            "__exit__".to_owned(),
            PyValue::native_fn("Cursor.__exit__", |_, args, _| {
                if let Some(PyValue::Instance(inst)) = args.first()
                    && let Some(data_rc) = inst.borrow().native_data.clone()
                    && let Some(state) = data_rc.borrow_mut().downcast_mut::<CursorState>()
                {
                    state.closed = true;
                }
                Ok(PyValue::Bool(false))
            }),
        );
    }
    cls
}

fn build_cursor_description(columns: &[String]) -> PyValue {
    if columns.is_empty() {
        return PyValue::None;
    }
    let items: Vec<PyValue> = columns
        .iter()
        .map(|c| {
            PyValue::Tuple(vec![
                PyValue::Str(c.clone()),
                PyValue::None,
                PyValue::None,
                PyValue::None,
                PyValue::None,
                PyValue::None,
                PyValue::Bool(true),
            ])
        })
        .collect();
    PyValue::Tuple(items)
}

struct ConnState {
    db: Rc<RefCell<HanaDatabase>>,
    closed: bool,
}

fn make_connection_class(cursor_cls: Rc<PyClass>) -> Rc<PyClass> {
    let cls = PyClass::new("Connection", Vec::new());
    {
        let mut attrs = cls.attrs.borrow_mut();
        attrs.insert(
            "cursor".to_owned(),
            PyValue::native_fn("Connection.cursor", move |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new(
                        "TypeError",
                        "expected Connection instance",
                    ));
                };
                let data_rc = inst.borrow().native_data.clone().unwrap();
                let guard = data_rc.borrow();
                let state = guard.downcast_ref::<ConnState>().unwrap();
                if state.closed {
                    return Err(PyException::new("RuntimeError", "Connection is closed"));
                }
                let db = Rc::clone(&state.db);
                drop(guard);
                let cur = PyInstance::with_native(
                    Rc::clone(&cursor_cls),
                    Rc::new(RefCell::new(CursorState {
                        db,
                        columns: Vec::new(),
                        rows: Vec::new(),
                        pos: 0,
                        rowcount: -1,
                        closed: false,
                    })),
                );
                if let PyValue::Instance(ci) = &cur {
                    ci.borrow_mut()
                        .attrs
                        .insert("description".to_owned(), PyValue::None);
                    ci.borrow_mut()
                        .attrs
                        .insert("rowcount".to_owned(), PyValue::Int(-1));
                }
                Ok(cur)
            }),
        );
        attrs.insert(
            "commit".to_owned(),
            PyValue::native_fn("Connection.commit", |_, _, _| Ok(PyValue::None)),
        );
        attrs.insert(
            "rollback".to_owned(),
            PyValue::native_fn("Connection.rollback", |_, _, _| Ok(PyValue::None)),
        );
        attrs.insert(
            "close".to_owned(),
            PyValue::native_fn("Connection.close", |_, args, _| {
                if let Some(PyValue::Instance(inst)) = args.first()
                    && let Some(data_rc) = inst.borrow().native_data.clone()
                    && let Some(state) = data_rc.borrow_mut().downcast_mut::<ConnState>()
                {
                    state.closed = true;
                }
                Ok(PyValue::None)
            }),
        );
        attrs.insert(
            "isconnected".to_owned(),
            PyValue::native_fn("Connection.isconnected", |_, args, _| {
                let open = if let Some(PyValue::Instance(inst)) = args.first()
                    && let Some(data_rc) = inst.borrow().native_data.clone()
                {
                    data_rc
                        .borrow()
                        .downcast_ref::<ConnState>()
                        .is_some_and(|s| !s.closed)
                } else {
                    false
                };
                Ok(PyValue::Bool(open))
            }),
        );
        attrs.insert(
            "__enter__".to_owned(),
            PyValue::native_fn("Connection.__enter__", |_, args, _| {
                Ok(args.into_iter().next().unwrap_or(PyValue::None))
            }),
        );
        attrs.insert(
            "__exit__".to_owned(),
            PyValue::native_fn("Connection.__exit__", |_, args, _| {
                if let Some(PyValue::Instance(inst)) = args.first()
                    && let Some(data_rc) = inst.borrow().native_data.clone()
                    && let Some(state) = data_rc.borrow_mut().downcast_mut::<ConnState>()
                {
                    state.closed = true;
                }
                Ok(PyValue::Bool(false))
            }),
        );
    }
    cls
}

fn build_hdbcli_dbapi(db: Rc<RefCell<HanaDatabase>>) -> PyValue {
    let cursor_cls = make_cursor_class();
    let conn_cls = make_connection_class(cursor_cls);
    let m = PyModule::new("hdbcli.dbapi");
    {
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert(
            "connect".to_owned(),
            PyValue::native_fn("hdbcli.dbapi.connect", move |_, _, kwargs| {
                let conn = PyInstance::with_native(
                    Rc::clone(&conn_cls),
                    Rc::new(RefCell::new(ConnState {
                        db: Rc::clone(&db),
                        closed: false,
                    })),
                );
                if let PyValue::Instance(ci) = &conn {
                    let host = kwargs
                        .get("address")
                        .map(|v| v.to_str_basic())
                        .unwrap_or_else(|| "sandbox.hana.cloud.sap.internal".to_owned());
                    ci.borrow_mut()
                        .attrs
                        .insert("address".to_owned(), PyValue::Str(host));
                }
                Ok(conn)
            }),
        );
        attrs.attrs.insert(
            "Error".to_owned(),
            PyValue::Class(PyClass::new("hdbcli.dbapi.Error", Vec::new())),
        );
    }
    PyValue::Module(m)
}

fn build_hdbcli_root(db: Rc<RefCell<HanaDatabase>>) -> PyValue {
    let m = PyModule::new("hdbcli");
    m.borrow_mut()
        .attrs
        .insert("dbapi".to_owned(), build_hdbcli_dbapi(db));
    PyValue::Module(m)
}

// ==================== hana_ml / hana_ml.dataframe ====================

#[derive(Clone)]
struct HanaDfSpec {
    db: Rc<RefCell<HanaDatabase>>,
    base_table: Option<String>,
    base_sql: Option<String>,
    select_cols: Option<Vec<String>>,
    filters: Vec<String>,
    order_by: Vec<(String, bool)>,
    limit: Option<usize>,
}

impl HanaDfSpec {
    fn build_sql(&self) -> String {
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
            Some(t) => format!("\"{}\"", t.trim().trim_matches('"')),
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
}

struct CollectedDfData {
    columns: Vec<String>,
    rows: Vec<Vec<PyValue>>,
}

impl CollectedDfData {
    fn row_to_dict(&self, row_idx: usize) -> PyValue {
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

    fn format_table(&self) -> String {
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

fn make_collected_df_class() -> Rc<PyClass> {
    let cls = PyClass::new("PandasDataFrame", Vec::new());
    {
        let cls_head = Rc::clone(&cls);
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "__len__".to_owned(),
            PyValue::native_fn("DataFrame.__len__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Int(0));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<CollectedDfData>().unwrap();
                Ok(PyValue::Int(data.rows.len() as i64))
            }),
        );

        attrs.insert(
            "__str__".to_owned(),
            PyValue::native_fn("DataFrame.__str__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Str("DataFrame()".to_owned()));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<CollectedDfData>().unwrap();
                Ok(PyValue::Str(data.format_table()))
            }),
        );

        attrs.insert(
            "__repr__".to_owned(),
            PyValue::native_fn("DataFrame.__repr__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::Str("DataFrame()".to_owned()));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<CollectedDfData>().unwrap();
                Ok(PyValue::Str(data.format_table()))
            }),
        );

        attrs.insert(
            "__getitem__".to_owned(),
            PyValue::native_fn("DataFrame.__getitem__", |_, args, _| {
                let (Some(PyValue::Instance(i)), Some(idx)) = (args.first(), args.get(1)) else {
                    return Err(PyException::new("TypeError", "DataFrame.__getitem__"));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<CollectedDfData>().unwrap();
                match idx {
                    PyValue::Str(col_name) => {
                        let col_idx = data
                            .columns
                            .iter()
                            .position(|c| c.eq_ignore_ascii_case(col_name))
                            .ok_or_else(|| PyException::new("KeyError", format!("'{col_name}'")))?;
                        let vals: Vec<PyValue> = data
                            .rows
                            .iter()
                            .map(|r| r.get(col_idx).cloned().unwrap_or(PyValue::None))
                            .collect();
                        Ok(PyValue::list(vals))
                    }
                    other => {
                        let n = other.as_int().ok_or_else(|| {
                            PyException::new("TypeError", "DataFrame index must be int or str")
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
            "__iter__".to_owned(),
            PyValue::native_fn("DataFrame.__iter__", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::list(Vec::new()));
                };
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<CollectedDfData>().unwrap();
                let rows: Vec<PyValue> =
                    (0..data.rows.len()).map(|r| data.row_to_dict(r)).collect();
                Ok(PyValue::list(rows))
            }),
        );

        attrs.insert(
            "to_dict".to_owned(),
            PyValue::native_fn("DataFrame.to_dict", |_, args, kwargs| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::list(Vec::new()));
                };
                let orient = args
                    .get(1)
                    .or_else(|| kwargs.get("orient"))
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "records".to_owned());
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<CollectedDfData>().unwrap();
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
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected DataFrame"));
                };
                let n = args.get(1).and_then(|v| v.as_int()).unwrap_or(5).max(0) as usize;
                let drc = i.borrow().native_data.clone().unwrap();
                let g = drc.borrow();
                let data = g.downcast_ref::<CollectedDfData>().unwrap();
                let sub = CollectedDfData {
                    columns: data.columns.clone(),
                    rows: data.rows.iter().take(n).cloned().collect(),
                };
                Ok(make_collected_df_instance(Rc::clone(&cls_head), sub))
            }),
        );
    }
    cls
}

fn make_collected_df_instance(cls: Rc<PyClass>, data: CollectedDfData) -> PyValue {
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

fn make_hana_df_class(collected_cls: Rc<PyClass>) -> Rc<PyClass> {
    let cls = PyClass::new("DataFrame", Vec::new());
    {
        let cls_head = Rc::clone(&cls);
        let cls_filter = Rc::clone(&cls);
        let cls_select = Rc::clone(&cls);
        let cls_sort = Rc::clone(&cls);
        let mut attrs = cls.attrs.borrow_mut();

        attrs.insert(
            "head".to_owned(),
            PyValue::native_fn("hana_ml.DataFrame.head", move |_, args, _| {
                let spec = extract_df_spec(&args)?;
                let n = args.get(1).and_then(|v| v.as_int()).unwrap_or(5).max(0) as usize;
                let mut next = spec;
                next.limit = Some(n);
                Ok(PyInstance::with_native(
                    Rc::clone(&cls_head),
                    Rc::new(RefCell::new(next)),
                ))
            }),
        );

        attrs.insert(
            "filter".to_owned(),
            PyValue::native_fn("hana_ml.DataFrame.filter", move |_, args, _| {
                let mut next = extract_df_spec(&args)?;
                let cond = args.get(1).map(|v| v.to_str_basic()).ok_or_else(|| {
                    PyException::new("TypeError", "filter() requires condition string")
                })?;
                next.filters.push(cond);
                Ok(PyInstance::with_native(
                    Rc::clone(&cls_filter),
                    Rc::new(RefCell::new(next)),
                ))
            }),
        );

        attrs.insert(
            "select".to_owned(),
            PyValue::native_fn("hana_ml.DataFrame.select", move |vm, args, _| {
                let mut next = extract_df_spec(&args)?;
                let mut cols = Vec::new();
                for arg in args.iter().skip(1) {
                    match arg {
                        PyValue::Str(s) => cols.push(s.clone()),
                        other => {
                            for item in vm.to_iterable_vec(other)? {
                                cols.push(item.to_str_basic());
                            }
                        }
                    }
                }
                next.select_cols = Some(cols);
                Ok(PyInstance::with_native(
                    Rc::clone(&cls_select),
                    Rc::new(RefCell::new(next)),
                ))
            }),
        );

        attrs.insert(
            "sort".to_owned(),
            PyValue::native_fn("hana_ml.DataFrame.sort", move |vm, args, kwargs| {
                let mut next = extract_df_spec(&args)?;
                let cols_arg = args
                    .get(1)
                    .ok_or_else(|| PyException::new("TypeError", "sort() requires column(s)"))?;
                let desc = args
                    .get(2)
                    .or_else(|| kwargs.get("desc"))
                    .is_some_and(|v| v.is_truthy());
                let mut ob = Vec::new();
                match cols_arg {
                    PyValue::Str(s) => ob.push((s.clone(), desc)),
                    other => {
                        for item in vm.to_iterable_vec(other)? {
                            ob.push((item.to_str_basic(), desc));
                        }
                    }
                }
                next.order_by = ob;
                Ok(PyInstance::with_native(
                    Rc::clone(&cls_sort),
                    Rc::new(RefCell::new(next)),
                ))
            }),
        );

        attrs.insert(
            "count".to_owned(),
            PyValue::native_fn("hana_ml.DataFrame.count", |_, args, _| {
                let spec = extract_df_spec(&args)?;
                let sql = spec.build_sql();
                let res = spec
                    .db
                    .borrow_mut()
                    .execute(&sql, &[])
                    .map_err(|e| PyException::new("RuntimeError", e))?;
                Ok(PyValue::Int(res.rows.len() as i64))
            }),
        );

        attrs.insert(
            "__prop_columns".to_owned(),
            PyValue::native_fn("hana_ml.DataFrame.columns", |_, args, _| {
                let spec = extract_df_spec(&args)?;
                if let Some(cols) = &spec.select_cols {
                    return Ok(PyValue::list(
                        cols.iter().cloned().map(PyValue::Str).collect(),
                    ));
                }
                if let Some(tbl) = &spec.base_table
                    && let Some(t) = spec.db.borrow().get_table(tbl)
                {
                    return Ok(PyValue::list(
                        t.columns.iter().cloned().map(PyValue::Str).collect(),
                    ));
                }
                let sql = spec.build_sql();
                let res = spec
                    .db
                    .borrow_mut()
                    .execute(&sql, &[])
                    .map_err(|e| PyException::new("RuntimeError", e))?;
                Ok(PyValue::list(
                    res.columns.into_iter().map(PyValue::Str).collect(),
                ))
            }),
        );

        attrs.insert(
            "collect".to_owned(),
            PyValue::native_fn("hana_ml.DataFrame.collect", move |_, args, _| {
                let spec = extract_df_spec(&args)?;
                let sql = spec.build_sql();
                let res = spec
                    .db
                    .borrow_mut()
                    .execute(&sql, &[])
                    .map_err(|e| PyException::new("RuntimeError", e))?;
                let rows: Vec<Vec<PyValue>> = res
                    .rows
                    .iter()
                    .map(|r| r.iter().map(PyValue::from_sql).collect())
                    .collect();
                let collected = CollectedDfData {
                    columns: res.columns,
                    rows,
                };
                Ok(make_collected_df_instance(
                    Rc::clone(&collected_cls),
                    collected,
                ))
            }),
        );
    }
    cls
}

fn extract_df_spec(args: &[PyValue]) -> Result<HanaDfSpec, PyException> {
    let Some(PyValue::Instance(inst)) = args.first() else {
        return Err(PyException::new("TypeError", "expected hana_ml DataFrame"));
    };
    let drc = inst.borrow().native_data.clone().unwrap();
    let guard = drc.borrow();
    guard
        .downcast_ref::<HanaDfSpec>()
        .cloned()
        .ok_or_else(|| PyException::new("RuntimeError", "Invalid DataFrame state"))
}

fn build_hana_ml_dataframe(db: Rc<RefCell<HanaDatabase>>) -> PyValue {
    let collected_cls = make_collected_df_class();
    let df_cls = make_hana_df_class(collected_cls);
    let cc_cls = PyClass::new("ConnectionContext", Vec::new());
    {
        let cc_new = Rc::clone(&cc_cls);
        let df_tbl = Rc::clone(&df_cls);
        let df_sql = Rc::clone(&df_cls);
        let db_new = Rc::clone(&db);
        let mut attrs = cc_cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("ConnectionContext.__new__", move |_, _, _| {
                Ok(PyInstance::with_native(
                    Rc::clone(&cc_new),
                    Rc::new(RefCell::new(Rc::clone(&db_new))),
                ))
            }),
        );

        attrs.insert(
            "table".to_owned(),
            PyValue::native_fn("ConnectionContext.table", move |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected ConnectionContext"));
                };
                let table_name = args
                    .get(1)
                    .map(|v| v.to_str_basic())
                    .ok_or_else(|| PyException::new("TypeError", "table() requires table name"))?;
                let drc = inst.borrow().native_data.clone().unwrap();
                let db_rc = drc
                    .borrow()
                    .downcast_ref::<Rc<RefCell<HanaDatabase>>>()
                    .unwrap()
                    .clone();
                let spec = HanaDfSpec {
                    db: db_rc,
                    base_table: Some(table_name),
                    base_sql: None,
                    select_cols: None,
                    filters: Vec::new(),
                    order_by: Vec::new(),
                    limit: None,
                };
                Ok(PyInstance::with_native(
                    Rc::clone(&df_tbl),
                    Rc::new(RefCell::new(spec)),
                ))
            }),
        );

        attrs.insert(
            "sql".to_owned(),
            PyValue::native_fn("ConnectionContext.sql", move |_, args, _| {
                let Some(PyValue::Instance(inst)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected ConnectionContext"));
                };
                let query = args.get(1).map(|v| v.to_str_basic()).ok_or_else(|| {
                    PyException::new("TypeError", "sql() requires SQL query string")
                })?;
                let drc = inst.borrow().native_data.clone().unwrap();
                let db_rc = drc
                    .borrow()
                    .downcast_ref::<Rc<RefCell<HanaDatabase>>>()
                    .unwrap()
                    .clone();
                let spec = HanaDfSpec {
                    db: db_rc,
                    base_table: None,
                    base_sql: Some(query),
                    select_cols: None,
                    filters: Vec::new(),
                    order_by: Vec::new(),
                    limit: None,
                };
                Ok(PyInstance::with_native(
                    Rc::clone(&df_sql),
                    Rc::new(RefCell::new(spec)),
                ))
            }),
        );

        attrs.insert(
            "get_tables".to_owned(),
            PyValue::native_fn("ConnectionContext.get_tables", move |_, _, _| {
                let names: Vec<PyValue> = db
                    .borrow()
                    .table_names()
                    .into_iter()
                    .map(PyValue::Str)
                    .collect();
                Ok(PyValue::list(names))
            }),
        );

        attrs.insert(
            "close".to_owned(),
            PyValue::native_fn("ConnectionContext.close", |_, _, _| Ok(PyValue::None)),
        );
        attrs.insert(
            "__enter__".to_owned(),
            PyValue::native_fn("ConnectionContext.__enter__", |_, args, _| {
                Ok(args.into_iter().next().unwrap_or(PyValue::None))
            }),
        );
        attrs.insert(
            "__exit__".to_owned(),
            PyValue::native_fn("ConnectionContext.__exit__", |_, _, _| {
                Ok(PyValue::Bool(false))
            }),
        );
    }

    let m = PyModule::new("hana_ml.dataframe");
    {
        let mut attrs = m.borrow_mut();
        attrs
            .attrs
            .insert("ConnectionContext".to_owned(), PyValue::Class(cc_cls));
        attrs
            .attrs
            .insert("DataFrame".to_owned(), PyValue::Class(df_cls));
    }
    PyValue::Module(m)
}

fn build_hana_ml_root(db: Rc<RefCell<HanaDatabase>>) -> PyValue {
    let m = PyModule::new("hana_ml");
    m.borrow_mut()
        .attrs
        .insert("dataframe".to_owned(), build_hana_ml_dataframe(db));
    PyValue::Module(m)
}

// ==================== gen_ai_hub ====================

fn generate_grounded_response(model: &str, messages: &[(String, String)]) -> String {
    let user_prompt = messages
        .iter()
        .rev()
        .find(|(role, _)| role == "user")
        .map(|(_, c)| c.as_str())
        .or_else(|| messages.last().map(|(_, c)| c.as_str()))
        .unwrap_or("");
    let combined: String = messages
        .iter()
        .map(|(_, c)| c.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    // Extract grounded context lines/titles if supplied in a RAG prompt
    let mut cited_lines: Vec<String> = Vec::new();
    for line in combined.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let is_relevant = trimmed.starts_with('-')
            || trimmed.starts_with('*')
            || trimmed.starts_with('[')
            || lower.contains("sap hana cloud")
            || lower.contains("generative ai hub")
            || lower.contains("cap odata")
            || lower.contains("approuter")
            || lower.contains("abap cloud")
            || lower.contains("multi-target")
            || lower.contains("cosine_similarity")
            || lower.contains("real_vector");
        if is_relevant && trimmed.len() <= 220 && !cited_lines.iter().any(|l| l == trimmed) {
            cited_lines.push(trimmed.trim_start_matches(['-', '*', ' ']).to_owned());
        }
    }

    if !cited_lines.is_empty() {
        let top_citations = cited_lines
            .into_iter()
            .take(3)
            .collect::<Vec<_>>()
            .join("; ");
        format!(
            "[SAP Generative AI Hub ({model})] Based on the retrieved SAP knowledge context ({top_citations}), SAP HANA Cloud Vector Engine stores embeddings as REAL_VECTOR and ranks semantic relevance with COSINE_SIMILARITY so SAP Generative AI Hub on SAP AI Core can produce grounded RAG answers."
        )
    } else {
        let snippet: String = user_prompt.chars().take(120).collect();
        format!(
            "[SAP Generative AI Hub ({model})] Response for query \"{snippet}\": Use SAP Business AI Platform services (SAP AI Core, SAP Generative AI Hub, and SAP HANA Cloud) for clean-core enterprise AI workloads."
        )
    }
}

fn make_simple_obj(cls_name: &str, fields: Vec<(&str, PyValue)>) -> PyValue {
    let cls = PyClass::new(cls_name, Vec::new());
    let inst = PyInstance::instantiate(cls);
    if let PyValue::Instance(i) = &inst {
        let mut b = i.borrow_mut();
        for (k, v) in fields {
            b.attrs.insert(k.to_owned(), v);
        }
    }
    inst
}

fn extract_messages(vm: &mut Vm<'_>, val: &PyValue) -> Result<Vec<(String, String)>, PyException> {
    match val {
        PyValue::Str(s) => Ok(vec![("user".to_owned(), s.clone())]),
        other => {
            let items = vm.to_iterable_vec(other)?;
            let mut out = Vec::new();
            for item in items {
                match item {
                    PyValue::Dict(d) => {
                        let entries = d.borrow();
                        let role = dict_get(&entries, &PyValue::Str("role".to_owned()))
                            .map(|v| v.to_str_basic())
                            .unwrap_or_else(|| "user".to_owned());
                        let content = dict_get(&entries, &PyValue::Str("content".to_owned()))
                            .map(|v| v.to_str_basic())
                            .unwrap_or_default();
                        out.push((role, content));
                    }
                    PyValue::Tuple(t) if t.len() >= 2 => {
                        out.push((t[0].to_str_basic(), t[1].to_str_basic()));
                    }
                    v => out.push(("user".to_owned(), v.to_str_basic())),
                }
            }
            Ok(out)
        }
    }
}

fn build_gen_ai_hub_native_openai() -> PyValue {
    let completions_create =
        PyValue::native_fn("openai.chat.completions.create", |vm, args, kwargs| {
            let model = kwargs
                .get("model_name")
                .or_else(|| kwargs.get("model"))
                .map(|v| v.to_str_basic())
                .unwrap_or_else(|| "gpt-4o".to_owned());
            let msgs_val = kwargs
                .get("messages")
                .or_else(|| args.first())
                .cloned()
                .unwrap_or_else(|| PyValue::list(Vec::new()));
            let messages = extract_messages(vm, &msgs_val)?;
            let content = generate_grounded_response(&model, &messages);
            let prompt_tokens = messages
                .iter()
                .map(|(_, c)| c.split_whitespace().count() as i64)
                .sum::<i64>()
                .max(1);
            let completion_tokens = content.split_whitespace().count() as i64;

            let msg_obj = make_simple_obj(
                "ChatCompletionMessage",
                vec![
                    ("role", PyValue::Str("assistant".to_owned())),
                    ("content", PyValue::Str(content)),
                ],
            );
            let choice_obj = make_simple_obj(
                "Choice",
                vec![
                    ("index", PyValue::Int(0)),
                    ("message", msg_obj),
                    ("finish_reason", PyValue::Str("stop".to_owned())),
                ],
            );
            let usage_obj = make_simple_obj(
                "CompletionUsage",
                vec![
                    ("prompt_tokens", PyValue::Int(prompt_tokens)),
                    ("completion_tokens", PyValue::Int(completion_tokens)),
                    (
                        "total_tokens",
                        PyValue::Int(prompt_tokens + completion_tokens),
                    ),
                ],
            );
            Ok(make_simple_obj(
                "ChatCompletion",
                vec![
                    ("id", PyValue::Str("chatcmpl-sap-genai-hub-001".to_owned())),
                    ("model", PyValue::Str(model)),
                    ("choices", PyValue::list(vec![choice_obj])),
                    ("usage", usage_obj),
                ],
            ))
        });

    let completions_obj = make_simple_obj("Completions", vec![("create", completions_create)]);
    let chat_obj = make_simple_obj("Chat", vec![("completions", completions_obj)]);

    let embeddings_create = PyValue::native_fn("openai.embeddings.create", |vm, args, kwargs| {
        let model = kwargs
            .get("model_name")
            .or_else(|| kwargs.get("model"))
            .map(|v| v.to_str_basic())
            .unwrap_or_else(|| "text-embedding-3-small".to_owned());
        let input_val = kwargs
            .get("input")
            .or_else(|| args.first())
            .ok_or_else(|| PyException::new("TypeError", "embeddings.create() missing 'input'"))?;

        let texts: Vec<String> = match input_val {
            PyValue::Str(s) => vec![s.clone()],
            other => vm
                .to_iterable_vec(other)?
                .into_iter()
                .map(|v| v.to_str_basic())
                .collect(),
        };

        let mut data_items = Vec::with_capacity(texts.len());
        let mut total_tokens = 0i64;
        for (idx, text) in texts.iter().enumerate() {
            total_tokens += text.split_whitespace().count().max(1) as i64;
            let emb: Vec<PyValue> = deterministic_embedding(text)
                .into_iter()
                .map(PyValue::Float)
                .collect();
            data_items.push(make_simple_obj(
                "Embedding",
                vec![
                    ("index", PyValue::Int(idx as i64)),
                    ("embedding", PyValue::list(emb)),
                    ("object", PyValue::Str("embedding".to_owned())),
                ],
            ));
        }

        let usage_obj = make_simple_obj(
            "EmbeddingUsage",
            vec![
                ("prompt_tokens", PyValue::Int(total_tokens)),
                ("total_tokens", PyValue::Int(total_tokens)),
            ],
        );
        Ok(make_simple_obj(
            "CreateEmbeddingResponse",
            vec![
                ("model", PyValue::Str(model)),
                ("data", PyValue::list(data_items)),
                ("usage", usage_obj),
            ],
        ))
    });

    let embeddings_obj = make_simple_obj("Embeddings", vec![("create", embeddings_create)]);

    let m = PyModule::new("gen_ai_hub.proxy.native.openai");
    {
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert("chat".to_owned(), chat_obj);
        attrs.attrs.insert("embeddings".to_owned(), embeddings_obj);
    }
    PyValue::Module(m)
}

fn build_gen_ai_hub_langchain_openai() -> PyValue {
    let chat_cls = PyClass::new("ChatOpenAI", Vec::new());
    {
        let cc = Rc::clone(&chat_cls);
        let mut attrs = chat_cls.attrs.borrow_mut();
        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("ChatOpenAI.__new__", move |_, args, kwargs| {
                let model = kwargs
                    .get("proxy_model_name")
                    .or_else(|| kwargs.get("model_name"))
                    .or_else(|| args.get(1))
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "gpt-4o".to_owned());
                let inst = PyInstance::instantiate(Rc::clone(&cc));
                if let PyValue::Instance(i) = &inst {
                    i.borrow_mut()
                        .attrs
                        .insert("proxy_model_name".to_owned(), PyValue::Str(model));
                }
                Ok(inst)
            }),
        );
        attrs.insert(
            "invoke".to_owned(),
            PyValue::native_fn("ChatOpenAI.invoke", |vm, args, _| {
                let model = match args.first() {
                    Some(PyValue::Instance(i)) => i
                        .borrow()
                        .attrs
                        .get("proxy_model_name")
                        .map(|v| v.to_str_basic())
                        .unwrap_or_else(|| "gpt-4o".to_owned()),
                    _ => "gpt-4o".to_owned(),
                };
                let prompt_val = args.get(1).cloned().unwrap_or(PyValue::Str(String::new()));
                let messages = extract_messages(vm, &prompt_val)?;
                let content = generate_grounded_response(&model, &messages);
                Ok(make_simple_obj(
                    "AIMessage",
                    vec![
                        ("content", PyValue::Str(content)),
                        (
                            "response_metadata",
                            PyValue::dict(vec![(
                                PyValue::Str("model_name".to_owned()),
                                PyValue::Str(model),
                            )]),
                        ),
                    ],
                ))
            }),
        );
    }

    let emb_cls = PyClass::new("OpenAIEmbeddings", Vec::new());
    {
        let ec = Rc::clone(&emb_cls);
        let mut attrs = emb_cls.attrs.borrow_mut();
        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("OpenAIEmbeddings.__new__", move |_, args, kwargs| {
                let model = kwargs
                    .get("proxy_model_name")
                    .or_else(|| args.get(1))
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "text-embedding-3-small".to_owned());
                let inst = PyInstance::instantiate(Rc::clone(&ec));
                if let PyValue::Instance(i) = &inst {
                    i.borrow_mut()
                        .attrs
                        .insert("proxy_model_name".to_owned(), PyValue::Str(model));
                }
                Ok(inst)
            }),
        );
        attrs.insert(
            "embed_query".to_owned(),
            PyValue::native_fn("OpenAIEmbeddings.embed_query", |_, args, _| {
                let text = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                let vec: Vec<PyValue> = deterministic_embedding(&text)
                    .into_iter()
                    .map(PyValue::Float)
                    .collect();
                Ok(PyValue::list(vec))
            }),
        );
        attrs.insert(
            "embed_documents".to_owned(),
            PyValue::native_fn("OpenAIEmbeddings.embed_documents", |vm, args, _| {
                let docs = args.get(1).ok_or_else(|| {
                    PyException::new("TypeError", "embed_documents() requires list of strings")
                })?;
                let mut out = Vec::new();
                for item in vm.to_iterable_vec(docs)? {
                    let vec: Vec<PyValue> = deterministic_embedding(&item.to_str_basic())
                        .into_iter()
                        .map(PyValue::Float)
                        .collect();
                    out.push(PyValue::list(vec));
                }
                Ok(PyValue::list(out))
            }),
        );
    }

    let m = PyModule::new("gen_ai_hub.proxy.langchain.openai");
    {
        let mut attrs = m.borrow_mut();
        attrs
            .attrs
            .insert("ChatOpenAI".to_owned(), PyValue::Class(chat_cls));
        attrs
            .attrs
            .insert("OpenAIEmbeddings".to_owned(), PyValue::Class(emb_cls));
    }
    PyValue::Module(m)
}

fn build_gen_ai_hub_proxy_native() -> PyValue {
    let m = PyModule::new("gen_ai_hub.proxy.native");
    m.borrow_mut()
        .attrs
        .insert("openai".to_owned(), build_gen_ai_hub_native_openai());
    PyValue::Module(m)
}

fn build_gen_ai_hub_proxy_langchain() -> PyValue {
    let m = PyModule::new("gen_ai_hub.proxy.langchain");
    m.borrow_mut()
        .attrs
        .insert("openai".to_owned(), build_gen_ai_hub_langchain_openai());
    PyValue::Module(m)
}

fn build_gen_ai_hub_proxy() -> PyValue {
    let m = PyModule::new("gen_ai_hub.proxy");
    {
        let mut attrs = m.borrow_mut();
        attrs
            .attrs
            .insert("native".to_owned(), build_gen_ai_hub_proxy_native());
        attrs
            .attrs
            .insert("langchain".to_owned(), build_gen_ai_hub_proxy_langchain());
    }
    PyValue::Module(m)
}

fn build_gen_ai_hub_root() -> PyValue {
    let m = PyModule::new("gen_ai_hub");
    m.borrow_mut()
        .attrs
        .insert("proxy".to_owned(), build_gen_ai_hub_proxy());
    PyValue::Module(m)
}

// ==================== ai_core_sdk ====================

fn sample_deployments() -> Vec<PyValue> {
    let specs = [
        (
            "d-gpt4o-sandbox-001",
            "cfg-gpt4o-001",
            "foundation-models",
            "RUNNING",
            "gpt-4o",
            "https://api.ai.sandbox.sap.internal/v2/inference/deployments/d-gpt4o-sandbox-001",
        ),
        (
            "d-emb3-sandbox-002",
            "cfg-emb3-002",
            "foundation-models",
            "RUNNING",
            "text-embedding-3-small",
            "https://api.ai.sandbox.sap.internal/v2/inference/deployments/d-emb3-sandbox-002",
        ),
        (
            "d-claude35-sandbox-003",
            "cfg-claude35-003",
            "foundation-models",
            "RUNNING",
            "claude-3.5-sonnet",
            "https://api.ai.sandbox.sap.internal/v2/inference/deployments/d-claude35-sandbox-003",
        ),
    ];
    specs
        .into_iter()
        .map(|(id, cfg, scen, status, model, url)| {
            let details = PyValue::dict(vec![(
                PyValue::Str("resources".to_owned()),
                PyValue::dict(vec![(
                    PyValue::Str("backend_details".to_owned()),
                    PyValue::dict(vec![(
                        PyValue::Str("model".to_owned()),
                        PyValue::dict(vec![(
                            PyValue::Str("name".to_owned()),
                            PyValue::Str(model.to_owned()),
                        )]),
                    )]),
                )]),
            )]);
            make_simple_obj(
                "Deployment",
                vec![
                    ("id", PyValue::Str(id.to_owned())),
                    ("configuration_id", PyValue::Str(cfg.to_owned())),
                    ("scenario_id", PyValue::Str(scen.to_owned())),
                    ("status", PyValue::Str(status.to_owned())),
                    ("model_name", PyValue::Str(model.to_owned())),
                    ("deployment_url", PyValue::Str(url.to_owned())),
                    ("details", details),
                ],
            )
        })
        .collect()
}

fn build_ai_core_v2_client_module() -> PyValue {
    let client_cls = PyClass::new("AICoreV2Client", Vec::new());
    {
        let cc = Rc::clone(&client_cls);
        let mut attrs = client_cls.attrs.borrow_mut();
        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("AICoreV2Client.__new__", move |_, _, kwargs| {
                let deployment_api = make_simple_obj(
                    "DeploymentAPI",
                    vec![
                        (
                            "query",
                            PyValue::native_fn("deployment.query", |_, _, qkw| {
                                let mut deps = sample_deployments();
                                if let Some(status_f) = qkw.get("status") {
                                    let want = status_f.to_str_basic().to_uppercase();
                                    deps.retain(|d| {
                                        if let PyValue::Instance(i) = d {
                                            i.borrow().attrs.get("status").is_some_and(|v| {
                                                v.to_str_basic().to_uppercase() == want
                                            })
                                        } else {
                                            false
                                        }
                                    });
                                }
                                let count = deps.len() as i64;
                                Ok(make_simple_obj(
                                    "DeploymentQueryResponse",
                                    vec![
                                        ("count", PyValue::Int(count)),
                                        ("resources", PyValue::list(deps)),
                                    ],
                                ))
                            }),
                        ),
                        (
                            "get",
                            PyValue::native_fn("deployment.get", |_, args, _| {
                                let dep_id =
                                    args.first().map(|v| v.to_str_basic()).ok_or_else(|| {
                                        PyException::new(
                                            "TypeError",
                                            "deployment.get() requires id",
                                        )
                                    })?;
                                for d in sample_deployments() {
                                    if let PyValue::Instance(i) = &d
                                        && i.borrow()
                                            .attrs
                                            .get("id")
                                            .is_some_and(|v| v.to_str_basic() == dep_id)
                                    {
                                        return Ok(d);
                                    }
                                }
                                Err(PyException::new(
                                    "KeyError",
                                    format!("SAP AI Core deployment '{dep_id}' not found"),
                                ))
                            }),
                        ),
                    ],
                );

                let scenario_api = make_simple_obj(
                    "ScenarioAPI",
                    vec![(
                        "query",
                        PyValue::native_fn("scenario.query", |_, _, _| {
                            let scenarios = vec![
                                make_simple_obj(
                                    "Scenario",
                                    vec![
                                        ("id", PyValue::Str("foundation-models".to_owned())),
                                        (
                                            "name",
                                            PyValue::Str(
                                                "SAP Generative AI Hub Foundation Models"
                                                    .to_owned(),
                                            ),
                                        ),
                                    ],
                                ),
                                make_simple_obj(
                                    "Scenario",
                                    vec![
                                        ("id", PyValue::Str("hana-rag-pipeline".to_owned())),
                                        (
                                            "name",
                                            PyValue::Str(
                                                "SAP HANA Cloud Vector RAG Pipeline".to_owned(),
                                            ),
                                        ),
                                    ],
                                ),
                            ];
                            Ok(make_simple_obj(
                                "ScenarioQueryResponse",
                                vec![
                                    ("count", PyValue::Int(scenarios.len() as i64)),
                                    ("resources", PyValue::list(scenarios)),
                                ],
                            ))
                        }),
                    )],
                );

                let config_api = make_simple_obj(
                    "ConfigurationAPI",
                    vec![(
                        "query",
                        PyValue::native_fn("configuration.query", |_, _, _| {
                            let cfgs = vec![
                                make_simple_obj(
                                    "Configuration",
                                    vec![
                                        ("id", PyValue::Str("cfg-gpt4o-001".to_owned())),
                                        ("name", PyValue::Str("gpt-4o-config".to_owned())),
                                        (
                                            "scenario_id",
                                            PyValue::Str("foundation-models".to_owned()),
                                        ),
                                    ],
                                ),
                                make_simple_obj(
                                    "Configuration",
                                    vec![
                                        ("id", PyValue::Str("cfg-emb3-002".to_owned())),
                                        (
                                            "name",
                                            PyValue::Str(
                                                "text-embedding-3-small-config".to_owned(),
                                            ),
                                        ),
                                        (
                                            "scenario_id",
                                            PyValue::Str("foundation-models".to_owned()),
                                        ),
                                    ],
                                ),
                            ];
                            Ok(make_simple_obj(
                                "ConfigurationQueryResponse",
                                vec![
                                    ("count", PyValue::Int(cfgs.len() as i64)),
                                    ("resources", PyValue::list(cfgs)),
                                ],
                            ))
                        }),
                    )],
                );

                let inst = PyInstance::instantiate(Rc::clone(&cc));
                if let PyValue::Instance(i) = &inst {
                    let mut b = i.borrow_mut();
                    b.attrs.insert("deployment".to_owned(), deployment_api);
                    b.attrs.insert("scenario".to_owned(), scenario_api);
                    b.attrs.insert("configuration".to_owned(), config_api);
                    b.attrs.insert(
                        "resource_group".to_owned(),
                        PyValue::Str(
                            kwargs
                                .get("resource_group")
                                .map(|v| v.to_str_basic())
                                .unwrap_or_else(|| "default".to_owned()),
                        ),
                    );
                }
                Ok(inst)
            }),
        );
    }

    let m = PyModule::new("ai_core_sdk.ai_core_v2_client");
    m.borrow_mut()
        .attrs
        .insert("AICoreV2Client".to_owned(), PyValue::Class(client_cls));
    PyValue::Module(m)
}

fn build_ai_core_sdk_root() -> PyValue {
    let m = PyModule::new("ai_core_sdk");
    m.borrow_mut().attrs.insert(
        "ai_core_v2_client".to_owned(),
        build_ai_core_v2_client_module(),
    );
    PyValue::Module(m)
}

// ==================== cfenv ====================

fn parse_vcap_services_list(env_vars: &Rc<RefCell<Vec<(PyValue, PyValue)>>>) -> Vec<PyValue> {
    let raw = dict_get(
        &env_vars.borrow(),
        &PyValue::Str("VCAP_SERVICES".to_owned()),
    )
    .map(|v| v.to_str_basic())
    .unwrap_or_else(|| "{}".to_owned());
    let Ok(json_val) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    let Some(obj) = json_val.as_object() else {
        return Vec::new();
    };
    let mut services = Vec::new();
    for (group_label, arr_val) in obj {
        let Some(arr) = arr_val.as_array() else {
            continue;
        };
        for item in arr {
            let name = item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(group_label)
                .to_owned();
            let label = item
                .get("label")
                .and_then(|v| v.as_str())
                .unwrap_or(group_label)
                .to_owned();
            let plan = item
                .get("plan")
                .and_then(|v| v.as_str())
                .unwrap_or("default")
                .to_owned();
            let tags = item
                .get("tags")
                .map(PyValue::from_json)
                .unwrap_or_else(|| PyValue::list(Vec::new()));
            let credentials = item
                .get("credentials")
                .map(PyValue::from_json)
                .unwrap_or_else(|| PyValue::dict(Vec::new()));
            services.push(make_simple_obj(
                "Service",
                vec![
                    ("name", PyValue::Str(name)),
                    ("label", PyValue::Str(label)),
                    ("plan", PyValue::Str(plan)),
                    ("tags", tags),
                    ("credentials", credentials),
                    ("env", PyValue::from_json(item)),
                ],
            ));
        }
    }
    services
}

fn build_cfenv_module(env_vars: Rc<RefCell<Vec<(PyValue, PyValue)>>>) -> PyValue {
    let app_env_cls = PyClass::new("AppEnv", Vec::new());
    {
        let aec = Rc::clone(&app_env_cls);
        let env_for_new = Rc::clone(&env_vars);
        let env_for_get = Rc::clone(&env_vars);
        let env_for_gets = Rc::clone(&env_vars);
        let mut attrs = app_env_cls.attrs.borrow_mut();

        attrs.insert(
            "__new__".to_owned(),
            PyValue::native_fn("AppEnv.__new__", move |_, _, _| {
                let app_raw = dict_get(
                    &env_for_new.borrow(),
                    &PyValue::Str("VCAP_APPLICATION".to_owned()),
                )
                .map(|v| v.to_str_basic())
                .unwrap_or_else(|| "{}".to_owned());
                let app_json = serde_json::from_str::<serde_json::Value>(&app_raw)
                    .unwrap_or_else(|_| serde_json::json!({}));

                let inst = PyInstance::instantiate(Rc::clone(&aec));
                if let PyValue::Instance(i) = &inst {
                    let mut b = i.borrow_mut();
                    b.attrs.insert(
                        "name".to_owned(),
                        PyValue::Str(
                            app_json
                                .get("application_name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("sap-python-playground-app")
                                .to_owned(),
                        ),
                    );
                    b.attrs.insert(
                        "space".to_owned(),
                        PyValue::Str(
                            app_json
                                .get("space_name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("dev")
                                .to_owned(),
                        ),
                    );
                    b.attrs.insert(
                        "port".to_owned(),
                        PyValue::Int(
                            app_json
                                .get("port")
                                .and_then(|v| v.as_i64())
                                .unwrap_or(8080),
                        ),
                    );
                    b.attrs.insert(
                        "uris".to_owned(),
                        app_json
                            .get("uris")
                            .map(PyValue::from_json)
                            .unwrap_or_else(|| PyValue::list(Vec::new())),
                    );
                    b.attrs.insert(
                        "services".to_owned(),
                        PyValue::list(parse_vcap_services_list(&env_for_new)),
                    );
                }
                Ok(inst)
            }),
        );

        attrs.insert(
            "get_service".to_owned(),
            PyValue::native_fn("AppEnv.get_service", move |_, _, kwargs| {
                let want_name = kwargs.get("name").map(|v| v.to_str_basic());
                let want_label = kwargs.get("label").map(|v| v.to_str_basic());
                for svc in parse_vcap_services_list(&env_for_get) {
                    if let PyValue::Instance(i) = &svc {
                        let b = i.borrow();
                        let name_ok = want_name.as_ref().is_none_or(|wn| {
                            b.attrs.get("name").is_some_and(|v| v.to_str_basic() == *wn)
                        });
                        let label_ok = want_label.as_ref().is_none_or(|wl| {
                            b.attrs
                                .get("label")
                                .is_some_and(|v| v.to_str_basic() == *wl)
                        });
                        if name_ok && label_ok {
                            drop(b);
                            return Ok(svc);
                        }
                    }
                }
                Ok(PyValue::None)
            }),
        );

        attrs.insert(
            "get_services".to_owned(),
            PyValue::native_fn("AppEnv.get_services", move |_, _, kwargs| {
                let want_name = kwargs.get("name").map(|v| v.to_str_basic());
                let want_label = kwargs.get("label").map(|v| v.to_str_basic());
                let matched: Vec<PyValue> = parse_vcap_services_list(&env_for_gets)
                    .into_iter()
                    .filter(|svc| {
                        if let PyValue::Instance(i) = svc {
                            let b = i.borrow();
                            let name_ok = want_name.as_ref().is_none_or(|wn| {
                                b.attrs.get("name").is_some_and(|v| v.to_str_basic() == *wn)
                            });
                            let label_ok = want_label.as_ref().is_none_or(|wl| {
                                b.attrs
                                    .get("label")
                                    .is_some_and(|v| v.to_str_basic() == *wl)
                            });
                            name_ok && label_ok
                        } else {
                            false
                        }
                    })
                    .collect();
                Ok(PyValue::list(matched))
            }),
        );
    }

    let m = PyModule::new("cfenv");
    m.borrow_mut()
        .attrs
        .insert("AppEnv".to_owned(), PyValue::Class(app_env_cls));
    PyValue::Module(m)
}

// ==================== sap.cf_logging ====================

fn build_sap_cf_logging_mod() -> PyValue {
    let logger_cls = PyClass::new("CfLogger", Vec::new());
    {
        let mut attrs = logger_cls.attrs.borrow_mut();
        for (method, clevel, label) in [
            ("info", ConsoleLevel::Info, "INFO"),
            ("warning", ConsoleLevel::Warn, "WARNING"),
            ("warn", ConsoleLevel::Warn, "WARNING"),
            ("error", ConsoleLevel::Error, "ERROR"),
            ("debug", ConsoleLevel::Debug, "DEBUG"),
        ] {
            attrs.insert(
                method.to_owned(),
                PyValue::native_fn(format!("CfLogger.{method}"), move |vm, args, kwargs| {
                    let logger_name = match args.first() {
                        Some(PyValue::Instance(i)) => i
                            .borrow()
                            .attrs
                            .get("name")
                            .map(|v| v.to_str_basic())
                            .unwrap_or_else(|| "sap.cf_logging".to_owned()),
                        _ => "sap.cf_logging".to_owned(),
                    };
                    let msg = args.get(1).map(|v| v.to_str_basic()).unwrap_or_default();
                    let date = vm.ctx.date.as_deref().unwrap_or("2027-01-01");
                    let mut record = serde_json::json!({
                        "written_at": format!("{date}T12:00:00.000Z"),
                        "level": label,
                        "logger": logger_name,
                        "component_name": "sap-python-playground",
                        "runtime": "Cloud Foundry runtime on SAP platform",
                        "msg": msg
                    });
                    if let Some(obj) = record.as_object_mut() {
                        for (k, v) in kwargs {
                            if let Ok(jv) = v.to_json() {
                                obj.insert(k, jv);
                            }
                        }
                    }
                    let line = serde_json::to_string(&record).unwrap_or_default();
                    vm.console.push_with_data(clevel, line, Some(record));
                    Ok(PyValue::None)
                }),
            );
        }
    }

    let m = PyModule::new("sap.cf_logging.cf_logging");
    {
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert(
            "init".to_owned(),
            PyValue::native_fn("cf_logging.init", |_, _, _| Ok(PyValue::None)),
        );
        attrs.attrs.insert(
            "get_logger".to_owned(),
            PyValue::native_fn("cf_logging.get_logger", move |_, args, _| {
                let name = args
                    .first()
                    .map(|v| v.to_str_basic())
                    .unwrap_or_else(|| "sap.cf_logging".to_owned());
                let inst = PyInstance::instantiate(Rc::clone(&logger_cls));
                if let PyValue::Instance(i) = &inst {
                    i.borrow_mut()
                        .attrs
                        .insert("name".to_owned(), PyValue::Str(name));
                }
                Ok(inst)
            }),
        );
    }
    PyValue::Module(m)
}

fn build_sap_cf_logging_pkg() -> PyValue {
    let sub = build_sap_cf_logging_mod();
    let m = PyModule::new("sap.cf_logging");
    {
        let mut attrs = m.borrow_mut();
        attrs.attrs.insert("cf_logging".to_owned(), sub.clone());
        if let PyValue::Module(sub_rc) = &sub {
            for (k, v) in &sub_rc.borrow().attrs {
                attrs.attrs.insert(k.clone(), v.clone());
            }
        }
    }
    PyValue::Module(m)
}

fn build_sap_root() -> PyValue {
    let m = PyModule::new("sap");
    m.borrow_mut()
        .attrs
        .insert("cf_logging".to_owned(), build_sap_cf_logging_pkg());
    PyValue::Module(m)
}

// ==================== requests (Virtual Mesh Dispatch) ====================

fn parse_url_parts(url: &str) -> (String, String, BTreeMap<String, String>) {
    let mut query = BTreeMap::new();
    let (base, qs) = match url.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (url, None),
    };
    if let Some(q) = qs {
        for pair in q.split('&') {
            if pair.is_empty() {
                continue;
            }
            if let Some((k, v)) = pair.split_once('=') {
                query.insert(k.to_owned(), v.to_owned());
            } else {
                query.insert(pair.to_owned(), String::new());
            }
        }
    }
    let without_scheme = base
        .strip_prefix("https://")
        .or_else(|| base.strip_prefix("http://"))
        .unwrap_or(base);
    let path = if let Some(idx) = without_scheme.find('/') {
        without_scheme[idx..].to_owned()
    } else {
        "/".to_owned()
    };
    (base.to_owned(), path, query)
}

fn build_response_object(resp: VirtualHttpResponse) -> PyValue {
    let cls = PyClass::new("Response", Vec::new());
    {
        let mut attrs = cls.attrs.borrow_mut();
        attrs.insert(
            "json".to_owned(),
            PyValue::native_fn("Response.json", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Err(PyException::new("TypeError", "expected Response"));
                };
                let text = i
                    .borrow()
                    .attrs
                    .get("text")
                    .map(|v| v.to_str_basic())
                    .unwrap_or_default();
                let parsed: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
                    PyException::new("ValueError", format!("Invalid JSON response: {e}"))
                })?;
                Ok(PyValue::from_json(&parsed))
            }),
        );
        attrs.insert(
            "raise_for_status".to_owned(),
            PyValue::native_fn("Response.raise_for_status", |_, args, _| {
                let Some(PyValue::Instance(i)) = args.first() else {
                    return Ok(PyValue::None);
                };
                let status = i
                    .borrow()
                    .attrs
                    .get("status_code")
                    .and_then(|v| v.as_int())
                    .unwrap_or(200);
                if status >= 400 {
                    return Err(PyException::new(
                        "RuntimeError",
                        format!("HTTPError: {status}"),
                    ));
                }
                Ok(PyValue::None)
            }),
        );
    }

    let mut header_entries = Vec::new();
    for (k, v) in resp.headers {
        dict_set(&mut header_entries, PyValue::Str(k), PyValue::Str(v));
    }

    let inst = PyInstance::instantiate(cls);
    if let PyValue::Instance(i) = &inst {
        let mut b = i.borrow_mut();
        b.attrs.insert(
            "status_code".to_owned(),
            PyValue::Int(i64::from(resp.status)),
        );
        b.attrs.insert("text".to_owned(), PyValue::Str(resp.body));
        b.attrs
            .insert("headers".to_owned(), PyValue::dict(header_entries));
        b.attrs.insert(
            "ok".to_owned(),
            PyValue::Bool((200..400).contains(&resp.status)),
        );
    }
    inst
}

fn dispatch_requests_call(
    vm: &mut Vm<'_>,
    method: &str,
    args: Vec<PyValue>,
    kwargs: BTreeMap<String, PyValue>,
) -> Result<PyValue, PyException> {
    let url = args
        .first()
        .or_else(|| kwargs.get("url"))
        .map(|v| v.to_str_basic())
        .ok_or_else(|| PyException::new("TypeError", "requests missing required 'url' argument"))?;

    let (dest_url, path, mut query) = parse_url_parts(&url);

    if let Some(PyValue::Dict(pdict)) = kwargs.get("params") {
        for (k, v) in pdict.borrow().iter() {
            query.insert(k.to_str_basic(), v.to_str_basic());
        }
    }

    let mut headers = BTreeMap::new();
    if let Some(PyValue::Dict(hdict)) = kwargs.get("headers") {
        for (k, v) in hdict.borrow().iter() {
            headers.insert(k.to_str_basic(), v.to_str_basic());
        }
    }

    let body = if let Some(json_arg) = kwargs.get("json") {
        headers
            .entry("content-type".to_owned())
            .or_insert_with(|| "application/json".to_owned());
        let jv = json_arg.to_json()?;
        Some(serde_json::to_string(&jv).unwrap_or_else(|_| "{}".to_owned()))
    } else {
        kwargs.get("data").map(|data_arg| data_arg.to_str_basic())
    };

    let req = VirtualHttpRequest {
        method: method.to_uppercase(),
        path,
        headers,
        query,
        body,
        user: vm.ctx.user.clone(),
        roles: vm.ctx.roles.clone(),
        scopes: vm.ctx.scopes.clone(),
    };

    let resp = if let Some(mesh) = vm.mesh.as_deref_mut() {
        mesh.dispatch(&dest_url, req)
    } else {
        VirtualHttpResponse::error(
            503,
            "VIRTUAL_MESH_UNAVAILABLE",
            format!(
                "No Virtual SAP Business AI Platform Mesh handler attached for '{url}'. Direct outbound sockets are disabled in the WASM sandbox."
            ),
        )
    };

    Ok(build_response_object(resp))
}

fn build_requests_module() -> PyValue {
    let m = PyModule::new("requests");
    {
        let mut attrs = m.borrow_mut();
        for method in ["get", "post", "put", "patch", "delete"] {
            let upper = method.to_uppercase();
            attrs.attrs.insert(
                method.to_owned(),
                PyValue::native_fn(format!("requests.{method}"), move |vm, args, kwargs| {
                    dispatch_requests_call(vm, &upper, args, kwargs)
                }),
            );
        }
        attrs.attrs.insert(
            "request".to_owned(),
            PyValue::native_fn("requests.request", |vm, args, kwargs| {
                let method = args.first().map(|v| v.to_str_basic()).ok_or_else(|| {
                    PyException::new("TypeError", "requests.request() requires method")
                })?;
                let rest = if args.len() > 1 {
                    args[1..].to_vec()
                } else {
                    Vec::new()
                };
                dispatch_requests_call(vm, &method, rest, kwargs)
            }),
        );
    }
    PyValue::Module(m)
}
