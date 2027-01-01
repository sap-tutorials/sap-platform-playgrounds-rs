//! In-memory SAP HANA Cloud SQL + Vector Engine supporting `hdbcli` and `hana_ml`.

use crate::knowledge_graph::KnowledgeGraph;
use sap_playground_core::{
    MAX_DB_TABLE_ROWS, SeedTable, bookshop_seed_tables, cosine_similarity, dmo_seed_tables,
    hana_vector_seed_table, l2_distance,
};
use serde_json::Value as JsonValue;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Vector(Vec<f64>),
}

impl SqlValue {
    pub fn from_json(v: &JsonValue) -> Self {
        match v {
            JsonValue::Null => SqlValue::Null,
            JsonValue::Bool(b) => SqlValue::Bool(*b),
            JsonValue::Number(n) => {
                if let Some(i) = n.as_i64() {
                    SqlValue::Int(i)
                } else {
                    SqlValue::Float(n.as_f64().unwrap_or(0.0))
                }
            }
            JsonValue::String(s) => SqlValue::Str(s.clone()),
            JsonValue::Array(arr) => {
                if arr.iter().all(|x| x.is_number()) {
                    SqlValue::Vector(arr.iter().filter_map(|x| x.as_f64()).collect())
                } else {
                    SqlValue::Str(v.to_string())
                }
            }
            JsonValue::Object(_) => SqlValue::Str(v.to_string()),
        }
    }

    pub fn to_json(&self) -> JsonValue {
        match self {
            SqlValue::Null => JsonValue::Null,
            SqlValue::Bool(b) => JsonValue::Bool(*b),
            SqlValue::Int(i) => serde_json::json!(i),
            SqlValue::Float(f) => serde_json::json!(f),
            SqlValue::Str(s) => JsonValue::String(s.clone()),
            SqlValue::Vector(v) => JsonValue::String(format_vector(v)),
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            SqlValue::Int(i) => Some(*i as f64),
            SqlValue::Float(f) => Some(*f),
            SqlValue::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            SqlValue::Str(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> bool {
        match self {
            SqlValue::Null => false,
            SqlValue::Bool(b) => *b,
            SqlValue::Int(i) => *i != 0,
            SqlValue::Float(f) => *f != 0.0 && !f.is_nan(),
            SqlValue::Str(s) => !s.is_empty(),
            SqlValue::Vector(v) => !v.is_empty(),
        }
    }

    pub fn to_vector(&self) -> Result<Vec<f64>, String> {
        match self {
            SqlValue::Vector(v) => Ok(v.clone()),
            SqlValue::Str(s) => parse_vector_str(s),
            _ => Err(
                "SAP HANA Cloud Vector Engine: expected REAL_VECTOR or '[...]' string".to_owned(),
            ),
        }
    }

    pub fn display_str(&self) -> String {
        match self {
            SqlValue::Null => "NULL".to_owned(),
            SqlValue::Bool(b) => b.to_string(),
            SqlValue::Int(i) => i.to_string(),
            SqlValue::Float(f) => format!("{f}"),
            SqlValue::Str(s) => s.clone(),
            SqlValue::Vector(v) => format_vector(v),
        }
    }
}

pub fn format_vector(v: &[f64]) -> String {
    format!(
        "[{}]",
        v.iter()
            .map(|x| format!("{x:.4}"))
            .collect::<Vec<_>>()
            .join(",")
    )
}

pub fn parse_vector_str(s: &str) -> Result<Vec<f64>, String> {
    let trimmed = s.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|t| t.strip_suffix(']'))
        .ok_or_else(|| format!("Invalid REAL_VECTOR literal: '{trimmed}'"))?;
    if inner.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for part in inner.split(',') {
        let val: f64 = part
            .trim()
            .parse()
            .map_err(|_| format!("Invalid float element '{part}' in REAL_VECTOR"))?;
        out.push(val);
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct SqlResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<SqlValue>>,
    pub rowcount: i64,
}

#[derive(Debug, Clone)]
pub struct HanaDatabase {
    tables: BTreeMap<String, SeedTable>,
    kg: KnowledgeGraph,
}

impl Default for HanaDatabase {
    fn default() -> Self {
        Self::new_seeded()
    }
}

type MaterializedSource = (Vec<String>, Vec<BTreeMap<String, SqlValue>>);

impl HanaDatabase {
    pub fn new_seeded() -> Self {
        let mut db = Self {
            tables: BTreeMap::new(),
            kg: KnowledgeGraph::new_seeded(),
        };
        for t in dmo_seed_tables() {
            db.insert_seed_table(t);
        }
        for t in bookshop_seed_tables() {
            db.insert_seed_table(t);
        }
        db.insert_seed_table(hana_vector_seed_table());
        for t in titanic_seed_tables() {
            db.insert_seed_table(t);
        }
        db
    }

    pub fn knowledge_graph(&self) -> &KnowledgeGraph {
        &self.kg
    }

    pub fn knowledge_graph_mut(&mut self) -> &mut KnowledgeGraph {
        &mut self.kg
    }

    fn insert_seed_table(&mut self, table: SeedTable) {
        let key = normalize_table_name(&table.name);
        self.tables.insert(key, table);
    }

    pub fn table_names(&self) -> Vec<String> {
        self.tables.values().map(|t| t.name.clone()).collect()
    }

    pub fn get_table(&self, name: &str) -> Option<&SeedTable> {
        let key = normalize_table_name(name);
        self.tables.get(&key)
    }

    pub fn snapshot_tables(&self) -> Vec<SeedTable> {
        self.tables.values().cloned().collect()
    }

    pub fn execute_with_inline_table(
        &mut self,
        inline: &SeedTable,
        sql: &str,
        params: &[SqlValue],
    ) -> Result<SqlResult, String> {
        let key = normalize_table_name(&inline.name);
        let prev = self.tables.insert(key.clone(), inline.clone());
        let res = self.execute(sql, params);
        match prev {
            Some(old) => {
                self.tables.insert(key, old);
            }
            None => {
                self.tables.remove(&key);
            }
        }
        res
    }

    pub fn execute(&mut self, sql: &str, params: &[SqlValue]) -> Result<SqlResult, String> {
        let tokens = lex_sql(sql)?;
        let mut parser = SqlParser::new(tokens, params);
        let stmt = parser.parse_stmt()?;
        match stmt {
            SqlStmt::Select(sel) => self.exec_select(*sel),
            SqlStmt::CreateTable {
                name,
                if_not_exists,
                columns,
            } => self.exec_create_table(&name, if_not_exists, columns),
            SqlStmt::DropTable { name, if_exists } => self.exec_drop_table(&name, if_exists),
            SqlStmt::Insert {
                table,
                columns,
                values,
            } => self.exec_insert(&table, columns, values),
            SqlStmt::Update {
                table,
                assignments,
                where_clause,
            } => self.exec_update(&table, assignments, where_clause),
            SqlStmt::Delete {
                table,
                where_clause,
            } => self.exec_delete(&table, where_clause),
            SqlStmt::Call { proc_name, args } => self.exec_call(&proc_name, args),
        }
    }

    fn exec_call(&mut self, proc_name: &str, args: Vec<SqlValue>) -> Result<SqlResult, String> {
        let base = strip_quotes_and_schema(proc_name).to_ascii_uppercase();
        if base == "SPARQL_EXECUTE" {
            let sparql = args
                .first()
                .map(SqlValue::display_str)
                .ok_or_else(|| {
                    "SAP HANA Cloud Knowledge Graph Engine: SYS.SPARQL_EXECUTE requires a SPARQL query string"
                        .to_owned()
                })?;
            let res = self.kg.execute(&sparql)?;
            return Ok(SqlResult {
                columns: res.columns,
                rows: res.rows,
                rowcount: res.affected,
            });
        }
        Err(format!(
            "Unsupported SAP HANA Cloud stored procedure '{proc_name}'"
        ))
    }

    fn exec_create_table(
        &mut self,
        name: &str,
        if_not_exists: bool,
        columns: Vec<String>,
    ) -> Result<SqlResult, String> {
        let key = normalize_table_name(name);
        if self.tables.contains_key(&key) {
            if if_not_exists {
                return Ok(SqlResult {
                    columns: Vec::new(),
                    rows: Vec::new(),
                    rowcount: 0,
                });
            }
            return Err(format!(
                "SAP HANA Cloud SQL error: table '{name}' already exists"
            ));
        }
        self.tables.insert(
            key,
            SeedTable {
                name: strip_quotes_and_schema(name),
                columns,
                rows: Vec::new(),
            },
        );
        Ok(SqlResult {
            columns: Vec::new(),
            rows: Vec::new(),
            rowcount: 0,
        })
    }

    fn exec_drop_table(&mut self, name: &str, if_exists: bool) -> Result<SqlResult, String> {
        let key = normalize_table_name(name);
        if self.tables.remove(&key).is_none() && !if_exists {
            return Err(format!(
                "SAP HANA Cloud SQL error: table '{name}' does not exist"
            ));
        }
        Ok(SqlResult {
            columns: Vec::new(),
            rows: Vec::new(),
            rowcount: 0,
        })
    }

    fn exec_insert(
        &mut self,
        table_name: &str,
        columns: Option<Vec<String>>,
        value_rows: Vec<Vec<SqlExpr>>,
    ) -> Result<SqlResult, String> {
        let key = normalize_table_name(table_name);
        let table = self
            .tables
            .get_mut(&key)
            .ok_or_else(|| format!("SAP HANA Cloud SQL error: unknown table '{table_name}'"))?;

        let target_cols: Vec<String> = match columns {
            Some(cols) => cols
                .into_iter()
                .map(|c| resolve_col_name(&table.columns, &c).unwrap_or(c))
                .collect(),
            None => table.columns.clone(),
        };

        let mut inserted = 0i64;
        let empty_row = BTreeMap::new();
        for expr_row in value_rows {
            if table.rows.len() >= MAX_DB_TABLE_ROWS {
                return Err(format!(
                    "SANDBOX_DB_LIMIT: table '{}' exceeded {MAX_DB_TABLE_ROWS} rows",
                    table.name
                ));
            }
            if expr_row.len() != target_cols.len() {
                return Err(format!(
                    "SAP HANA Cloud SQL error: INSERT column count ({}) does not match VALUES count ({})",
                    target_cols.len(),
                    expr_row.len()
                ));
            }
            let mut new_row: BTreeMap<String, JsonValue> = BTreeMap::new();
            for col in &table.columns {
                new_row.insert(col.clone(), JsonValue::Null);
            }
            for (col, expr) in target_cols.iter().zip(expr_row.iter()) {
                let val = eval_expr(expr, &empty_row)?;
                new_row.insert(col.clone(), val.to_json());
            }
            table.rows.push(new_row);
            inserted += 1;
        }

        Ok(SqlResult {
            columns: Vec::new(),
            rows: Vec::new(),
            rowcount: inserted,
        })
    }

    fn exec_update(
        &mut self,
        table_name: &str,
        assignments: Vec<(String, SqlExpr)>,
        where_clause: Option<SqlExpr>,
    ) -> Result<SqlResult, String> {
        let key = normalize_table_name(table_name);
        let table = self
            .tables
            .get_mut(&key)
            .ok_or_else(|| format!("SAP HANA Cloud SQL error: unknown table '{table_name}'"))?;

        let cols = table.columns.clone();
        let mut updated = 0i64;

        for row in &mut table.rows {
            let env = json_row_to_sql_env(row);
            let matches = match &where_clause {
                Some(w) => eval_expr(w, &env)?.as_bool(),
                None => true,
            };
            if matches {
                for (col, expr) in &assignments {
                    let resolved = resolve_col_name(&cols, col).unwrap_or_else(|| col.clone());
                    let val = eval_expr(expr, &env)?;
                    row.insert(resolved, val.to_json());
                }
                updated += 1;
            }
        }

        Ok(SqlResult {
            columns: Vec::new(),
            rows: Vec::new(),
            rowcount: updated,
        })
    }

    fn exec_delete(
        &mut self,
        table_name: &str,
        where_clause: Option<SqlExpr>,
    ) -> Result<SqlResult, String> {
        let key = normalize_table_name(table_name);
        let table = self
            .tables
            .get_mut(&key)
            .ok_or_else(|| format!("SAP HANA Cloud SQL error: unknown table '{table_name}'"))?;

        let before = table.rows.len();
        if let Some(w) = where_clause {
            let mut kept = Vec::with_capacity(table.rows.len());
            for row in table.rows.drain(..) {
                let env = json_row_to_sql_env(&row);
                if !eval_expr(&w, &env)?.as_bool() {
                    kept.push(row);
                }
            }
            table.rows = kept;
        } else {
            table.rows.clear();
        }
        let deleted = (before - table.rows.len()) as i64;
        Ok(SqlResult {
            columns: Vec::new(),
            rows: Vec::new(),
            rowcount: deleted,
        })
    }

    fn materialize_source(
        &mut self,
        source: &TableSource,
        alias: Option<&str>,
    ) -> Result<MaterializedSource, String> {
        match source {
            TableSource::Named(name) => {
                let key = normalize_table_name(name);
                if key == "DUMMY" {
                    return Ok((Vec::new(), vec![BTreeMap::new()]));
                }
                let table = self
                    .tables
                    .get(&key)
                    .ok_or_else(|| format!("SAP HANA Cloud SQL error: unknown table '{name}'"))?;
                let prefix = alias.unwrap_or(&table.name);
                let short_name = strip_quotes_and_schema(&table.name).to_ascii_uppercase();
                let mut envs = Vec::with_capacity(table.rows.len());
                for r in &table.rows {
                    let mut env = json_row_to_sql_env(r);
                    for (k, v) in r {
                        let uk = k.to_ascii_uppercase();
                        let sv = SqlValue::from_json(v);
                        env.insert(
                            format!("{}.{}", prefix.to_ascii_uppercase(), uk),
                            sv.clone(),
                        );
                        env.insert(format!("{short_name}.{uk}"), sv);
                    }
                    envs.push(env);
                }
                Ok((table.columns.clone(), envs))
            }
            TableSource::SparqlTable(sparql) => {
                let res = self.kg.execute(sparql)?;
                let prefix = alias.unwrap_or("SPARQL_TABLE");
                let mut envs = Vec::with_capacity(res.rows.len());
                for row in res.rows {
                    let mut env = BTreeMap::new();
                    for (col, val) in res.columns.iter().zip(row) {
                        let ucol = col.to_ascii_uppercase();
                        env.insert(ucol.clone(), val.clone());
                        env.insert(format!("{}.{}", prefix.to_ascii_uppercase(), ucol), val);
                    }
                    envs.push(env);
                }
                Ok((res.columns, envs))
            }
        }
    }

    fn exec_select(&mut self, sel: SelectStmt) -> Result<SqlResult, String> {
        // Build source rows (supporting optional FROM DUMMY / no FROM / single table / SPARQL_TABLE / JOIN)
        let (base_columns, mut rows_env) = if let Some(from) = &sel.from {
            self.materialize_source(&from.source, from.alias.as_deref())?
        } else {
            (Vec::new(), vec![BTreeMap::new()])
        };

        // Handle JOINs if any
        let mut all_columns = base_columns;
        for join in &sel.joins {
            let (jcols, jrows) = self.materialize_source(&join.source, join.alias.as_deref())?;
            let jprefix = join.alias.as_deref().unwrap_or(match &join.source {
                TableSource::Named(n) => n.as_str(),
                TableSource::SparqlTable(_) => "SPARQL_TABLE",
            });
            for col in &jcols {
                if !all_columns.iter().any(|c| c.eq_ignore_ascii_case(col)) {
                    all_columns.push(col.clone());
                }
            }
            let mut joined = Vec::new();
            for left_env in &rows_env {
                let mut matched_any = false;
                for jr in &jrows {
                    let mut combined = left_env.clone();
                    for (k, sv) in jr {
                        combined.entry(k.clone()).or_insert_with(|| sv.clone());
                        if !k.contains('.') {
                            combined.insert(
                                format!("{}.{}", jprefix.to_ascii_uppercase(), k),
                                sv.clone(),
                            );
                        }
                    }
                    let cond_ok = match &join.on {
                        Some(on_expr) => eval_expr(on_expr, &combined)?.as_bool(),
                        None => true,
                    };
                    if cond_ok {
                        matched_any = true;
                        joined.push(combined);
                    }
                }
                if join.is_left && !matched_any {
                    let mut combined = left_env.clone();
                    for col in &jcols {
                        combined
                            .entry(col.to_ascii_uppercase())
                            .or_insert(SqlValue::Null);
                        combined.insert(
                            format!(
                                "{}.{}",
                                jprefix.to_ascii_uppercase(),
                                col.to_ascii_uppercase()
                            ),
                            SqlValue::Null,
                        );
                    }
                    joined.push(combined);
                }
            }
            rows_env = joined;
        }

        // WHERE
        if let Some(where_expr) = &sel.where_clause {
            let mut filtered = Vec::new();
            for env in rows_env {
                if eval_expr(where_expr, &env)?.as_bool() {
                    filtered.push(env);
                }
            }
            rows_env = filtered;
        }

        // Determine if this is an aggregate query
        let has_agg = !sel.group_by.is_empty()
            || sel.items.iter().any(|it| match it {
                SelectItem::Expr { expr, .. } => expr_has_aggregate(expr),
                SelectItem::Wildcard => false,
            });

        // Build projected columns & rows along with enriched env for ORDER BY
        let mut out_columns: Vec<String> = Vec::new();
        let mut projected: Vec<(Vec<SqlValue>, BTreeMap<String, SqlValue>)> = Vec::new();

        if has_agg {
            // Group rows
            type SqlRowGroup = (Vec<String>, Vec<BTreeMap<String, SqlValue>>);
            let mut groups: Vec<SqlRowGroup> = Vec::new();
            if sel.group_by.is_empty() {
                groups.push((Vec::new(), rows_env));
            } else {
                for env in rows_env {
                    let mut key = Vec::with_capacity(sel.group_by.len());
                    for gexpr in &sel.group_by {
                        key.push(eval_expr(gexpr, &env)?.display_str());
                    }
                    if let Some((_, bucket)) = groups.iter_mut().find(|(k, _)| k == &key) {
                        bucket.push(env);
                    } else {
                        groups.push((key, vec![env]));
                    }
                }
            }

            // Column headers
            for (idx, item) in sel.items.iter().enumerate() {
                match item {
                    SelectItem::Wildcard => {
                        for col in &all_columns {
                            out_columns.push(col.clone());
                        }
                    }
                    SelectItem::Expr { expr, alias } => {
                        out_columns.push(
                            alias
                                .clone()
                                .unwrap_or_else(|| default_expr_name(expr, idx)),
                        );
                    }
                }
            }

            for (_, group_rows) in groups {
                if let Some(having) = &sel.having
                    && !eval_agg_expr(having, &group_rows)?.as_bool()
                {
                    continue;
                }
                let mut row_vals = Vec::new();
                let mut sort_env = group_rows.first().cloned().unwrap_or_default();
                for (idx, item) in sel.items.iter().enumerate() {
                    match item {
                        SelectItem::Wildcard => {
                            let first = group_rows.first();
                            for col in &all_columns {
                                let v = first
                                    .and_then(|r| r.get(&col.to_ascii_uppercase()))
                                    .cloned()
                                    .unwrap_or(SqlValue::Null);
                                row_vals.push(v);
                            }
                        }
                        SelectItem::Expr { expr, alias } => {
                            let v = eval_agg_expr(expr, &group_rows)?;
                            let name = alias
                                .clone()
                                .unwrap_or_else(|| default_expr_name(expr, idx));
                            sort_env.insert(name.to_ascii_uppercase(), v.clone());
                            row_vals.push(v);
                        }
                    }
                }
                projected.push((row_vals, sort_env));
            }
        } else {
            for (idx, item) in sel.items.iter().enumerate() {
                match item {
                    SelectItem::Wildcard => {
                        for col in &all_columns {
                            out_columns.push(col.clone());
                        }
                    }
                    SelectItem::Expr { expr, alias } => {
                        out_columns.push(
                            alias
                                .clone()
                                .unwrap_or_else(|| default_expr_name(expr, idx)),
                        );
                    }
                }
            }

            for env in rows_env {
                let mut row_vals = Vec::new();
                let mut sort_env = env.clone();
                for (idx, item) in sel.items.iter().enumerate() {
                    match item {
                        SelectItem::Wildcard => {
                            for col in &all_columns {
                                let v = env
                                    .get(&col.to_ascii_uppercase())
                                    .cloned()
                                    .unwrap_or(SqlValue::Null);
                                row_vals.push(v);
                            }
                        }
                        SelectItem::Expr { expr, alias } => {
                            let v = eval_expr(expr, &env)?;
                            let name = alias
                                .clone()
                                .unwrap_or_else(|| default_expr_name(expr, idx));
                            sort_env.insert(name.to_ascii_uppercase(), v.clone());
                            row_vals.push(v);
                        }
                    }
                }
                projected.push((row_vals, sort_env));
            }
        }

        // DISTINCT
        if sel.distinct {
            let mut deduped: Vec<(Vec<SqlValue>, BTreeMap<String, SqlValue>)> = Vec::new();
            for item in projected {
                if !deduped.iter().any(|(r, _)| r == &item.0) {
                    deduped.push(item);
                }
            }
            projected = deduped;
        }

        // ORDER BY
        if !sel.order_by.is_empty() {
            let mut keyed: Vec<(Vec<SqlValue>, Vec<SqlValue>)> =
                Vec::with_capacity(projected.len());
            for (row_vals, sort_env) in projected {
                let mut keys = Vec::with_capacity(sel.order_by.len());
                for ob in &sel.order_by {
                    let k = if let SqlExpr::Literal(SqlValue::Int(pos)) = ob.expr {
                        let idx = pos.saturating_sub(1) as usize;
                        row_vals.get(idx).cloned().unwrap_or(SqlValue::Null)
                    } else {
                        eval_expr(&ob.expr, &sort_env)?
                    };
                    keys.push(k);
                }
                keyed.push((row_vals, keys));
            }
            keyed.sort_by(|(_, ka), (_, kb)| {
                for (i, ob) in sel.order_by.iter().enumerate() {
                    let ord = compare_sql_values(&ka[i], &kb[i]);
                    if ord != std::cmp::Ordering::Equal {
                        return if ob.desc { ord.reverse() } else { ord };
                    }
                }
                std::cmp::Ordering::Equal
            });
            projected = keyed
                .into_iter()
                .map(|(r, _)| (r, BTreeMap::new()))
                .collect();
        }

        let mut rows: Vec<Vec<SqlValue>> = projected.into_iter().map(|(r, _)| r).collect();

        // OFFSET / LIMIT / TOP
        if let Some(offset) = sel.offset {
            if offset >= rows.len() {
                rows.clear();
            } else {
                rows = rows.split_off(offset);
            }
        }
        let eff_limit = match (sel.top, sel.limit) {
            (Some(t), Some(l)) => Some(t.min(l)),
            (Some(t), None) => Some(t),
            (None, Some(l)) => Some(l),
            (None, None) => None,
        };
        if let Some(limit) = eff_limit {
            rows.truncate(limit);
        }

        let rowcount = rows.len() as i64;
        Ok(SqlResult {
            columns: out_columns,
            rows,
            rowcount,
        })
    }
}

fn normalize_table_name(name: &str) -> String {
    strip_quotes_and_schema(name).to_ascii_uppercase()
}

fn strip_quotes_and_schema(name: &str) -> String {
    let cleaned = name.trim();
    // If schema.table, take table part (respecting quotes)
    let part = if let Some(idx) = cleaned.rfind('.') {
        &cleaned[idx + 1..]
    } else {
        cleaned
    };
    part.trim().trim_matches('"').trim_matches('`').to_owned()
}

fn resolve_col_name(cols: &[String], target: &str) -> Option<String> {
    let clean = target.trim().trim_matches('"');
    cols.iter().find(|c| c.eq_ignore_ascii_case(clean)).cloned()
}

fn json_row_to_sql_env(row: &BTreeMap<String, JsonValue>) -> BTreeMap<String, SqlValue> {
    let mut env = BTreeMap::new();
    for (k, v) in row {
        env.insert(k.to_ascii_uppercase(), SqlValue::from_json(v));
    }
    env
}

fn default_expr_name(expr: &SqlExpr, idx: usize) -> String {
    match expr {
        SqlExpr::Column(name) => name.clone(),
        SqlExpr::Func { name, .. } => name.to_ascii_uppercase(),
        _ => format!("COL_{}", idx + 1),
    }
}

fn expr_has_aggregate(expr: &SqlExpr) -> bool {
    match expr {
        SqlExpr::Func { name, args } => {
            matches!(
                name.to_ascii_uppercase().as_str(),
                "COUNT" | "SUM" | "AVG" | "MIN" | "MAX"
            ) || args.iter().any(expr_has_aggregate)
        }
        SqlExpr::Binary { left, right, .. } => {
            expr_has_aggregate(left) || expr_has_aggregate(right)
        }
        SqlExpr::Unary { operand, .. } => expr_has_aggregate(operand),
        SqlExpr::Case {
            whens, else_expr, ..
        } => {
            whens
                .iter()
                .any(|(c, t)| expr_has_aggregate(c) || expr_has_aggregate(t))
                || else_expr.as_deref().is_some_and(expr_has_aggregate)
        }
        _ => false,
    }
}

fn eval_agg_expr(expr: &SqlExpr, rows: &[BTreeMap<String, SqlValue>]) -> Result<SqlValue, String> {
    match expr {
        SqlExpr::Func { name, args } => {
            let uname = name.to_ascii_uppercase();
            match uname.as_str() {
                "COUNT" => {
                    if args.is_empty() || matches!(args.first(), Some(SqlExpr::Wildcard)) {
                        return Ok(SqlValue::Int(rows.len() as i64));
                    }
                    let mut c = 0i64;
                    for r in rows {
                        if !matches!(eval_expr(&args[0], r)?, SqlValue::Null) {
                            c += 1;
                        }
                    }
                    Ok(SqlValue::Int(c))
                }
                "SUM" => {
                    let arg = args.first().ok_or("SUM() requires 1 argument")?;
                    let mut sum = 0.0;
                    let mut any = false;
                    let mut all_int = true;
                    let mut isum = 0i64;
                    for r in rows {
                        let v = eval_expr(arg, r)?;
                        match v {
                            SqlValue::Null => {}
                            SqlValue::Int(i) => {
                                any = true;
                                isum += i;
                                sum += i as f64;
                            }
                            other => {
                                if let Some(f) = other.as_f64() {
                                    any = true;
                                    all_int = false;
                                    sum += f;
                                }
                            }
                        }
                    }
                    if !any {
                        Ok(SqlValue::Null)
                    } else if all_int {
                        Ok(SqlValue::Int(isum))
                    } else {
                        Ok(SqlValue::Float(sum))
                    }
                }
                "AVG" => {
                    let arg = args.first().ok_or("AVG() requires 1 argument")?;
                    let mut sum = 0.0;
                    let mut count = 0usize;
                    for r in rows {
                        let v = eval_expr(arg, r)?;
                        if !matches!(v, SqlValue::Null)
                            && let Some(f) = v.as_f64()
                        {
                            sum += f;
                            count += 1;
                        }
                    }
                    if count == 0 {
                        Ok(SqlValue::Null)
                    } else {
                        Ok(SqlValue::Float(sum / count as f64))
                    }
                }
                "MIN" | "MAX" => {
                    let arg = args.first().ok_or("MIN/MAX() requires 1 argument")?;
                    let mut best: Option<SqlValue> = None;
                    for r in rows {
                        let v = eval_expr(arg, r)?;
                        if matches!(v, SqlValue::Null) {
                            continue;
                        }
                        best = match best {
                            None => Some(v),
                            Some(cur) => {
                                let ord = compare_sql_values(&v, &cur);
                                if (uname == "MIN" && ord == std::cmp::Ordering::Less)
                                    || (uname == "MAX" && ord == std::cmp::Ordering::Greater)
                                {
                                    Some(v)
                                } else {
                                    Some(cur)
                                }
                            }
                        };
                    }
                    Ok(best.unwrap_or(SqlValue::Null))
                }
                _ => {
                    let mut evaled = Vec::with_capacity(args.len());
                    for a in args {
                        evaled.push(eval_agg_expr(a, rows)?);
                    }
                    eval_scalar_func(&uname, evaled)
                }
            }
        }
        SqlExpr::Binary { left, op, right } => {
            let l = eval_agg_expr(left, rows)?;
            let r = eval_agg_expr(right, rows)?;
            eval_binary_op(l, *op, r)
        }
        SqlExpr::Unary { op, operand } => {
            let v = eval_agg_expr(operand, rows)?;
            eval_unary_op(*op, v)
        }
        _ => {
            let first = rows.first().cloned().unwrap_or_default();
            eval_expr(expr, &first)
        }
    }
}

fn eval_expr(expr: &SqlExpr, env: &BTreeMap<String, SqlValue>) -> Result<SqlValue, String> {
    match expr {
        SqlExpr::Literal(v) => Ok(v.clone()),
        SqlExpr::Wildcard => Ok(SqlValue::Null),
        SqlExpr::Column(name) => {
            let key = name.to_ascii_uppercase();
            if let Some(v) = env.get(&key) {
                return Ok(v.clone());
            }
            if let Some(dot) = key.rfind('.')
                && let Some(v) = env.get(&key[dot + 1..])
            {
                return Ok(v.clone());
            }
            match key.as_str() {
                "CURRENT_TIMESTAMP" | "CURRENT_UTCTIMESTAMP" => {
                    Ok(SqlValue::Str("2027-01-01 12:00:00.000000".to_owned()))
                }
                "CURRENT_DATE" | "CURRENT_UTCDATE" => Ok(SqlValue::Str("2027-01-01".to_owned())),
                "CURRENT_USER" | "SESSION_USER" => Ok(SqlValue::Str("DBADMIN".to_owned())),
                "CURRENT_SCHEMA" => Ok(SqlValue::Str("TITANIC".to_owned())),
                _ => Ok(SqlValue::Null),
            }
        }
        SqlExpr::Unary { op, operand } => {
            let v = eval_expr(operand, env)?;
            eval_unary_op(*op, v)
        }
        SqlExpr::Binary { left, op, right } => match op {
            SqlBinOp::And => {
                let l = eval_expr(left, env)?;
                if !l.as_bool() {
                    Ok(SqlValue::Bool(false))
                } else {
                    Ok(SqlValue::Bool(eval_expr(right, env)?.as_bool()))
                }
            }
            SqlBinOp::Or => {
                let l = eval_expr(left, env)?;
                if l.as_bool() {
                    Ok(SqlValue::Bool(true))
                } else {
                    Ok(SqlValue::Bool(eval_expr(right, env)?.as_bool()))
                }
            }
            _ => {
                let l = eval_expr(left, env)?;
                let r = eval_expr(right, env)?;
                eval_binary_op(l, *op, r)
            }
        },
        SqlExpr::IsNull { expr, negated } => {
            let is_null = matches!(eval_expr(expr, env)?, SqlValue::Null);
            Ok(SqlValue::Bool(if *negated { !is_null } else { is_null }))
        }
        SqlExpr::InList {
            expr,
            list,
            negated,
        } => {
            let target = eval_expr(expr, env)?;
            let mut found = false;
            for item in list {
                let v = eval_expr(item, env)?;
                if compare_sql_values(&target, &v) == std::cmp::Ordering::Equal {
                    found = true;
                    break;
                }
            }
            Ok(SqlValue::Bool(if *negated { !found } else { found }))
        }
        SqlExpr::Between {
            expr,
            low,
            high,
            negated,
        } => {
            let val = eval_expr(expr, env)?;
            let lo = eval_expr(low, env)?;
            let hi = eval_expr(high, env)?;
            let inside = compare_sql_values(&val, &lo) != std::cmp::Ordering::Less
                && compare_sql_values(&val, &hi) != std::cmp::Ordering::Greater;
            Ok(SqlValue::Bool(if *negated { !inside } else { inside }))
        }
        SqlExpr::Func { name, args } => {
            let mut evaled = Vec::with_capacity(args.len());
            for a in args {
                evaled.push(eval_expr(a, env)?);
            }
            eval_scalar_func(&name.to_ascii_uppercase(), evaled)
        }
        SqlExpr::Case { whens, else_expr } => {
            for (cond, then_e) in whens {
                if eval_expr(cond, env)?.as_bool() {
                    return eval_expr(then_e, env);
                }
            }
            if let Some(el) = else_expr {
                eval_expr(el, env)
            } else {
                Ok(SqlValue::Null)
            }
        }
    }
}

fn eval_unary_op(op: SqlUnaryOp, v: SqlValue) -> Result<SqlValue, String> {
    match op {
        SqlUnaryOp::Not => Ok(SqlValue::Bool(!v.as_bool())),
        SqlUnaryOp::Neg => match v {
            SqlValue::Int(i) => Ok(SqlValue::Int(-i)),
            SqlValue::Float(f) => Ok(SqlValue::Float(-f)),
            SqlValue::Null => Ok(SqlValue::Null),
            _ => Err("Cannot negate non-numeric SQL value".to_owned()),
        },
    }
}

fn eval_binary_op(l: SqlValue, op: SqlBinOp, r: SqlValue) -> Result<SqlValue, String> {
    match op {
        SqlBinOp::Eq => Ok(SqlValue::Bool(
            !matches!((&l, &r), (SqlValue::Null, _) | (_, SqlValue::Null))
                && compare_sql_values(&l, &r) == std::cmp::Ordering::Equal,
        )),
        SqlBinOp::NotEq => Ok(SqlValue::Bool(
            !matches!((&l, &r), (SqlValue::Null, _) | (_, SqlValue::Null))
                && compare_sql_values(&l, &r) != std::cmp::Ordering::Equal,
        )),
        SqlBinOp::Lt => Ok(SqlValue::Bool(
            compare_sql_values(&l, &r) == std::cmp::Ordering::Less,
        )),
        SqlBinOp::LtEq => Ok(SqlValue::Bool(
            compare_sql_values(&l, &r) != std::cmp::Ordering::Greater,
        )),
        SqlBinOp::Gt => Ok(SqlValue::Bool(
            compare_sql_values(&l, &r) == std::cmp::Ordering::Greater,
        )),
        SqlBinOp::GtEq => Ok(SqlValue::Bool(
            compare_sql_values(&l, &r) != std::cmp::Ordering::Less,
        )),
        SqlBinOp::Like { case_insensitive } => {
            let s = l.display_str();
            let pat = r.display_str();
            Ok(SqlValue::Bool(sql_like(&s, &pat, case_insensitive)))
        }
        SqlBinOp::Concat => Ok(SqlValue::Str(format!(
            "{}{}",
            l.display_str(),
            r.display_str()
        ))),
        SqlBinOp::Add => numeric_bin(l, r, |a, b| a + b, |a, b| a.wrapping_add(b)),
        SqlBinOp::Sub => numeric_bin(l, r, |a, b| a - b, |a, b| a.wrapping_sub(b)),
        SqlBinOp::Mul => numeric_bin(l, r, |a, b| a * b, |a, b| a.wrapping_mul(b)),
        SqlBinOp::Div => {
            let a = l.as_f64().ok_or("Division requires numeric operands")?;
            let b = r.as_f64().ok_or("Division requires numeric operands")?;
            if b == 0.0 {
                return Err("Division by zero in SAP HANA Cloud SQL".to_owned());
            }
            Ok(SqlValue::Float(a / b))
        }
        SqlBinOp::Mod => {
            let a = l.as_f64().ok_or("Modulo requires numeric operands")?;
            let b = r.as_f64().ok_or("Modulo requires numeric operands")?;
            if b == 0.0 {
                return Err("Modulo by zero in SAP HANA Cloud SQL".to_owned());
            }
            Ok(SqlValue::Float(a % b))
        }
        SqlBinOp::And | SqlBinOp::Or => unreachable!(),
    }
}

fn numeric_bin(
    l: SqlValue,
    r: SqlValue,
    fop: impl Fn(f64, f64) -> f64,
    iop: impl Fn(i64, i64) -> i64,
) -> Result<SqlValue, String> {
    match (l, r) {
        (SqlValue::Null, _) | (_, SqlValue::Null) => Ok(SqlValue::Null),
        (SqlValue::Int(a), SqlValue::Int(b)) => Ok(SqlValue::Int(iop(a, b))),
        (a, b) => {
            let fa = a.as_f64().ok_or("Arithmetic requires numeric operands")?;
            let fb = b.as_f64().ok_or("Arithmetic requires numeric operands")?;
            Ok(SqlValue::Float(fop(fa, fb)))
        }
    }
}

fn eval_scalar_func(name: &str, args: Vec<SqlValue>) -> Result<SqlValue, String> {
    match name {
        "TO_REAL_VECTOR" => {
            let arg = args.first().ok_or("TO_REAL_VECTOR() requires 1 argument")?;
            let vec = arg.to_vector()?;
            Ok(SqlValue::Vector(vec))
        }
        "COSINE_SIMILARITY" => {
            if args.len() != 2 {
                return Err("COSINE_SIMILARITY() requires 2 arguments".to_owned());
            }
            let va = args[0].to_vector()?;
            let vb = args[1].to_vector()?;
            Ok(SqlValue::Float(cosine_similarity(&va, &vb)))
        }
        "L2DISTANCE" => {
            if args.len() != 2 {
                return Err("L2DISTANCE() requires 2 arguments".to_owned());
            }
            let va = args[0].to_vector()?;
            let vb = args[1].to_vector()?;
            Ok(SqlValue::Float(l2_distance(&va, &vb)))
        }
        "CARDINALITY" => {
            let arg = args.first().ok_or("CARDINALITY() requires 1 argument")?;
            let v = arg.to_vector()?;
            Ok(SqlValue::Int(v.len() as i64))
        }
        "UPPER" => Ok(SqlValue::Str(
            args.first()
                .map(|v| v.display_str().to_uppercase())
                .unwrap_or_default(),
        )),
        "LOWER" => Ok(SqlValue::Str(
            args.first()
                .map(|v| v.display_str().to_lowercase())
                .unwrap_or_default(),
        )),
        "LENGTH" | "LEN" => Ok(SqlValue::Int(
            args.first()
                .map(|v| v.display_str().chars().count() as i64)
                .unwrap_or(0),
        )),
        "COALESCE" | "IFNULL" => {
            for a in args {
                if !matches!(a, SqlValue::Null) {
                    return Ok(a);
                }
            }
            Ok(SqlValue::Null)
        }
        "ROUND" => {
            let val = args.first().and_then(|v| v.as_f64()).unwrap_or(0.0);
            let digits = args.get(1).and_then(|v| v.as_f64()).unwrap_or(0.0) as i32;
            let factor = 10_f64.powi(digits);
            Ok(SqlValue::Float((val * factor).round() / factor))
        }
        "ABS" => match args.first() {
            Some(SqlValue::Int(i)) => Ok(SqlValue::Int(i.abs())),
            Some(v) => Ok(SqlValue::Float(v.as_f64().unwrap_or(0.0).abs())),
            None => Ok(SqlValue::Null),
        },
        "SUBSTRING" | "SUBSTR" => {
            let s = args.first().map(|v| v.display_str()).unwrap_or_default();
            let start = args.get(1).and_then(|v| v.as_f64()).unwrap_or(1.0).max(1.0) as usize - 1;
            let len = args
                .get(2)
                .and_then(|v| v.as_f64())
                .map(|n| n.max(0.0) as usize);
            let chars: Vec<char> = s.chars().collect();
            let slice = if start >= chars.len() {
                ""
            } else {
                let end = len
                    .map(|l| (start + l).min(chars.len()))
                    .unwrap_or(chars.len());
                return Ok(SqlValue::Str(chars[start..end].iter().collect()));
            };
            Ok(SqlValue::Str(slice.to_owned()))
        }
        "CAST" => Ok(args.into_iter().next().unwrap_or(SqlValue::Null)),
        "NOW" | "CURRENT_TIMESTAMP" | "CURRENT_UTCTIMESTAMP" => {
            Ok(SqlValue::Str("2027-01-01 12:00:00.000000".to_owned()))
        }
        "CURRENT_DATE" | "CURRENT_UTCDATE" => Ok(SqlValue::Str("2027-01-01".to_owned())),
        "CURRENT_USER" | "SESSION_USER" => Ok(SqlValue::Str("DBADMIN".to_owned())),
        "CURRENT_SCHEMA" => Ok(SqlValue::Str("TITANIC".to_owned())),
        _ => Err(format!("Unsupported SAP HANA Cloud SQL function '{name}'")),
    }
}

fn compare_sql_values(a: &SqlValue, b: &SqlValue) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (a, b) {
        (SqlValue::Null, SqlValue::Null) => Ordering::Equal,
        (SqlValue::Null, _) => Ordering::Less,
        (_, SqlValue::Null) => Ordering::Greater,
        (SqlValue::Int(x), SqlValue::Int(y)) => x.cmp(y),
        (SqlValue::Float(x), SqlValue::Float(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
        (SqlValue::Int(x), SqlValue::Float(y)) => {
            (*x as f64).partial_cmp(y).unwrap_or(Ordering::Equal)
        }
        (SqlValue::Float(x), SqlValue::Int(y)) => {
            x.partial_cmp(&(*y as f64)).unwrap_or(Ordering::Equal)
        }
        (SqlValue::Bool(x), SqlValue::Bool(y)) => x.cmp(y),
        (SqlValue::Str(x), SqlValue::Str(y)) => x.cmp(y),
        _ => a.display_str().cmp(&b.display_str()),
    }
}

fn sql_like(text: &str, pattern: &str, case_insensitive: bool) -> bool {
    let t: Vec<char> = if case_insensitive {
        text.to_lowercase().chars().collect()
    } else {
        text.chars().collect()
    };
    let p: Vec<char> = if case_insensitive {
        pattern.to_lowercase().chars().collect()
    } else {
        pattern.chars().collect()
    };
    let mut dp = vec![vec![false; p.len() + 1]; t.len() + 1];
    dp[0][0] = true;
    for j in 1..=p.len() {
        if p[j - 1] == '%' {
            dp[0][j] = dp[0][j - 1];
        }
    }
    for i in 1..=t.len() {
        for j in 1..=p.len() {
            if p[j - 1] == '%' {
                dp[i][j] = dp[i - 1][j] || dp[i][j - 1];
            } else if p[j - 1] == '_' || p[j - 1] == t[i - 1] {
                dp[i][j] = dp[i - 1][j - 1];
            }
        }
    }
    dp[t.len()][p.len()]
}

// ==================== SQL Lexer & Parser ====================

#[derive(Debug, Clone, PartialEq)]
enum SqlTok {
    Ident(String),
    QuotedIdent(String),
    Str(String),
    Number(String),
    Param,
    LParen,
    RParen,
    Comma,
    Dot,
    Star,
    Plus,
    Minus,
    Slash,
    Percent,
    Concat,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Semi,
    Eof,
}

fn lex_sql(sql: &str) -> Result<Vec<SqlTok>, String> {
    let chars: Vec<char> = sql.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        // -- comment
        if c == '-' && chars.get(i + 1) == Some(&'-') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '\'' {
            i += 1;
            let mut s = String::new();
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        s.push('\'');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                s.push(chars[i]);
                i += 1;
            }
            out.push(SqlTok::Str(s));
            continue;
        }
        if c == '"' || c == '`' {
            let quote = c;
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != quote {
                s.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                i += 1;
            }
            out.push(SqlTok::QuotedIdent(s));
            continue;
        }
        if c == '?' {
            out.push(SqlTok::Param);
            i += 1;
            continue;
        }
        if c == '%' && chars.get(i + 1) == Some(&'s') {
            out.push(SqlTok::Param);
            i += 2;
            continue;
        }
        if c == ':'
            && chars
                .get(i + 1)
                .is_some_and(|ch| ch.is_alphanumeric() || *ch == '_')
        {
            i += 1;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            out.push(SqlTok::Param);
            continue;
        }
        // Unquoted /DMO/TABLE style SAP namespace identifiers
        if c == '/'
            && chars
                .get(i + 1)
                .is_some_and(|ch| ch.is_alphabetic() || *ch == '_')
            && matches!(
                out.last(),
                Some(SqlTok::Ident(kw))
                    if matches!(
                        kw.to_ascii_uppercase().as_str(),
                        "FROM" | "JOIN" | "INTO" | "UPDATE" | "TABLE" | "EXISTS"
                    )
            )
        {
            let mut name = String::new();
            while i < chars.len()
                && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '/')
            {
                name.push(chars[i]);
                i += 1;
            }
            out.push(SqlTok::Ident(name));
            continue;
        }
        if c.is_ascii_digit() {
            let mut num = String::new();
            while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                num.push(chars[i]);
                i += 1;
            }
            out.push(SqlTok::Number(num));
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let mut id = String::new();
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                id.push(chars[i]);
                i += 1;
            }
            out.push(SqlTok::Ident(id));
            continue;
        }
        match (c, chars.get(i + 1)) {
            ('|', Some('|')) => {
                out.push(SqlTok::Concat);
                i += 2;
            }
            ('!', Some('=')) | ('<', Some('>')) => {
                out.push(SqlTok::NotEq);
                i += 2;
            }
            ('<', Some('=')) => {
                out.push(SqlTok::LtEq);
                i += 2;
            }
            ('>', Some('=')) => {
                out.push(SqlTok::GtEq);
                i += 2;
            }
            ('=', _) => {
                out.push(SqlTok::Eq);
                i += 1;
            }
            ('<', _) => {
                out.push(SqlTok::Lt);
                i += 1;
            }
            ('>', _) => {
                out.push(SqlTok::Gt);
                i += 1;
            }
            ('(', _) => {
                out.push(SqlTok::LParen);
                i += 1;
            }
            (')', _) => {
                out.push(SqlTok::RParen);
                i += 1;
            }
            (',', _) => {
                out.push(SqlTok::Comma);
                i += 1;
            }
            ('.', _) => {
                out.push(SqlTok::Dot);
                i += 1;
            }
            ('*', _) => {
                out.push(SqlTok::Star);
                i += 1;
            }
            ('+', _) => {
                out.push(SqlTok::Plus);
                i += 1;
            }
            ('-', _) => {
                out.push(SqlTok::Minus);
                i += 1;
            }
            ('/', _) => {
                out.push(SqlTok::Slash);
                i += 1;
            }
            ('%', _) => {
                out.push(SqlTok::Percent);
                i += 1;
            }
            (';', _) => {
                out.push(SqlTok::Semi);
                i += 1;
            }
            _ => return Err(format!("Unexpected character '{c}' in SQL query")),
        }
    }
    out.push(SqlTok::Eof);
    Ok(out)
}

#[derive(Debug, Clone)]
enum SqlStmt {
    Select(Box<SelectStmt>),
    CreateTable {
        name: String,
        if_not_exists: bool,
        columns: Vec<String>,
    },
    DropTable {
        name: String,
        if_exists: bool,
    },
    Insert {
        table: String,
        columns: Option<Vec<String>>,
        values: Vec<Vec<SqlExpr>>,
    },
    Update {
        table: String,
        assignments: Vec<(String, SqlExpr)>,
        where_clause: Option<SqlExpr>,
    },
    Delete {
        table: String,
        where_clause: Option<SqlExpr>,
    },
    Call {
        proc_name: String,
        args: Vec<SqlValue>,
    },
}

#[derive(Debug, Clone)]
enum TableSource {
    Named(String),
    SparqlTable(String),
}

#[derive(Debug, Clone)]
struct SelectStmt {
    distinct: bool,
    top: Option<usize>,
    items: Vec<SelectItem>,
    from: Option<TableRef>,
    joins: Vec<JoinClause>,
    where_clause: Option<SqlExpr>,
    group_by: Vec<SqlExpr>,
    having: Option<SqlExpr>,
    order_by: Vec<OrderByItem>,
    limit: Option<usize>,
    offset: Option<usize>,
}

#[derive(Debug, Clone)]
struct TableRef {
    source: TableSource,
    alias: Option<String>,
}

#[derive(Debug, Clone)]
struct JoinClause {
    is_left: bool,
    source: TableSource,
    alias: Option<String>,
    on: Option<SqlExpr>,
}

#[derive(Debug, Clone)]
enum SelectItem {
    Wildcard,
    Expr {
        expr: SqlExpr,
        alias: Option<String>,
    },
}

#[derive(Debug, Clone)]
struct OrderByItem {
    expr: SqlExpr,
    desc: bool,
}

#[derive(Debug, Clone)]
enum SqlExpr {
    Literal(SqlValue),
    Column(String),
    Wildcard,
    Unary {
        op: SqlUnaryOp,
        operand: Box<SqlExpr>,
    },
    Binary {
        left: Box<SqlExpr>,
        op: SqlBinOp,
        right: Box<SqlExpr>,
    },
    IsNull {
        expr: Box<SqlExpr>,
        negated: bool,
    },
    InList {
        expr: Box<SqlExpr>,
        list: Vec<SqlExpr>,
        negated: bool,
    },
    Between {
        expr: Box<SqlExpr>,
        low: Box<SqlExpr>,
        high: Box<SqlExpr>,
        negated: bool,
    },
    Func {
        name: String,
        args: Vec<SqlExpr>,
    },
    Case {
        whens: Vec<(SqlExpr, SqlExpr)>,
        else_expr: Option<Box<SqlExpr>>,
    },
}

#[derive(Debug, Clone, Copy)]
enum SqlUnaryOp {
    Not,
    Neg,
}

#[derive(Debug, Clone, Copy)]
enum SqlBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Concat,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Like { case_insensitive: bool },
    And,
    Or,
}

struct SqlParser<'a> {
    tokens: Vec<SqlTok>,
    pos: usize,
    params: &'a [SqlValue],
    param_idx: usize,
}

impl<'a> SqlParser<'a> {
    fn new(tokens: Vec<SqlTok>, params: &'a [SqlValue]) -> Self {
        Self {
            tokens,
            pos: 0,
            params,
            param_idx: 0,
        }
    }

    fn peek(&self) -> &SqlTok {
        self.tokens.get(self.pos).unwrap_or(&SqlTok::Eof)
    }

    fn advance(&mut self) -> SqlTok {
        let t = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        t
    }

    fn check_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), SqlTok::Ident(s) if s.eq_ignore_ascii_case(kw))
    }

    fn match_kw(&mut self, kw: &str) -> bool {
        if self.check_kw(kw) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect_kw(&mut self, kw: &str) -> Result<(), String> {
        if self.match_kw(kw) {
            Ok(())
        } else {
            Err(format!(
                "Expected SQL keyword '{kw}', found {:?}",
                self.peek()
            ))
        }
    }

    fn parse_ident_name(&mut self) -> Result<String, String> {
        let mut name = match self.advance() {
            SqlTok::Ident(s) | SqlTok::QuotedIdent(s) => s,
            other => return Err(format!("Expected identifier, found {other:?}")),
        };
        if matches!(self.peek(), SqlTok::Dot) {
            self.advance();
            let part = match self.advance() {
                SqlTok::Ident(s) | SqlTok::QuotedIdent(s) => s,
                other => return Err(format!("Expected identifier after '.', found {other:?}")),
            };
            name = format!("{name}.{part}");
        }
        Ok(name)
    }

    fn parse_usize(&mut self) -> Result<usize, String> {
        match self.advance() {
            SqlTok::Number(n) => n
                .parse::<usize>()
                .map_err(|_| format!("Expected positive integer, found '{n}'")),
            SqlTok::Param => {
                let v = self.next_param()?;
                v.as_f64()
                    .map(|f| f.max(0.0) as usize)
                    .ok_or_else(|| "Expected integer parameter".to_owned())
            }
            other => Err(format!("Expected integer, found {other:?}")),
        }
    }

    fn next_param(&mut self) -> Result<SqlValue, String> {
        let val = self.params.get(self.param_idx).cloned().ok_or_else(|| {
            format!(
                "Missing SQL bind parameter at index {} (only {} provided)",
                self.param_idx,
                self.params.len()
            )
        })?;
        self.param_idx += 1;
        Ok(val)
    }

    fn parse_stmt(&mut self) -> Result<SqlStmt, String> {
        let stmt = if self.check_kw("SELECT") {
            SqlStmt::Select(Box::new(self.parse_select()?))
        } else if self.check_kw("CREATE") {
            self.parse_create_table()?
        } else if self.check_kw("DROP") {
            self.parse_drop_table()?
        } else if self.check_kw("INSERT") {
            self.parse_insert()?
        } else if self.check_kw("UPDATE") {
            self.parse_update()?
        } else if self.check_kw("DELETE") {
            self.parse_delete()?
        } else if self.check_kw("CALL") {
            self.parse_call()?
        } else {
            return Err(format!(
                "Unsupported SQL statement starting with {:?}",
                self.peek()
            ));
        };
        while matches!(self.peek(), SqlTok::Semi) {
            self.advance();
        }
        Ok(stmt)
    }

    fn parse_call(&mut self) -> Result<SqlStmt, String> {
        self.expect_kw("CALL")?;
        let proc_name = self.parse_ident_name()?;
        let mut args = Vec::new();
        if matches!(self.peek(), SqlTok::LParen) {
            self.advance();
            while !matches!(self.peek(), SqlTok::RParen | SqlTok::Eof) {
                let val = match self.peek().clone() {
                    SqlTok::Param => {
                        self.advance();
                        // Allow unbound trailing OUT parameter placeholders (e.g. CALL SYS.SPARQL_EXECUTE('...', '', ?, ?))
                        if self.param_idx < self.params.len() {
                            let v = self.params[self.param_idx].clone();
                            self.param_idx += 1;
                            v
                        } else {
                            SqlValue::Null
                        }
                    }
                    _ => {
                        let expr = self.parse_expr()?;
                        eval_expr(&expr, &BTreeMap::new())?
                    }
                };
                args.push(val);
                if matches!(self.peek(), SqlTok::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            if !matches!(self.advance(), SqlTok::RParen) {
                return Err(format!("Expected ')' after CALL {proc_name}"));
            }
        }
        Ok(SqlStmt::Call { proc_name, args })
    }

    fn parse_table_source(&mut self) -> Result<TableSource, String> {
        if self.check_kw("SPARQL_TABLE") {
            self.advance();
            if !matches!(self.advance(), SqlTok::LParen) {
                return Err("Expected '(' after SPARQL_TABLE".to_owned());
            }
            let query = match self.advance() {
                SqlTok::Str(s) => s,
                SqlTok::Param => self.next_param()?.display_str(),
                other => {
                    return Err(format!(
                        "SPARQL_TABLE() expects a SPARQL string argument, found {other:?}"
                    ));
                }
            };
            if !matches!(self.advance(), SqlTok::RParen) {
                return Err("Expected ')' after SPARQL_TABLE query".to_owned());
            }
            Ok(TableSource::SparqlTable(query))
        } else {
            Ok(TableSource::Named(self.parse_ident_name()?))
        }
    }

    fn parse_select(&mut self) -> Result<SelectStmt, String> {
        self.expect_kw("SELECT")?;
        let distinct = self.match_kw("DISTINCT");
        let top = if self.match_kw("TOP") {
            Some(self.parse_usize()?)
        } else {
            None
        };

        let mut items = Vec::new();
        loop {
            if matches!(self.peek(), SqlTok::Star) {
                self.advance();
                items.push(SelectItem::Wildcard);
            } else {
                let expr = self.parse_expr()?;
                let alias = if self.match_kw("AS")
                    || matches!(self.peek(), SqlTok::Ident(s) if !is_clause_kw(s))
                    || matches!(self.peek(), SqlTok::QuotedIdent(_))
                {
                    Some(self.parse_ident_name()?)
                } else {
                    None
                };
                items.push(SelectItem::Expr { expr, alias });
            }
            if matches!(self.peek(), SqlTok::Comma) {
                self.advance();
            } else {
                break;
            }
        }

        let from = if self.match_kw("FROM") {
            let source = self.parse_table_source()?;
            let alias = if self.match_kw("AS")
                || matches!(self.peek(), SqlTok::Ident(s) if !is_clause_kw(s))
                || matches!(self.peek(), SqlTok::QuotedIdent(_))
            {
                Some(self.parse_ident_name()?)
            } else {
                None
            };
            Some(TableRef { source, alias })
        } else {
            None
        };

        let mut joins = Vec::new();
        loop {
            let is_left = if self.match_kw("LEFT") {
                self.match_kw("OUTER");
                self.expect_kw("JOIN")?;
                true
            } else if self.match_kw("INNER") {
                self.expect_kw("JOIN")?;
                false
            } else if self.match_kw("JOIN") {
                false
            } else {
                break;
            };
            let source = self.parse_table_source()?;
            let alias = if self.match_kw("AS")
                || matches!(self.peek(), SqlTok::Ident(s) if !is_clause_kw(s))
                || matches!(self.peek(), SqlTok::QuotedIdent(_))
            {
                Some(self.parse_ident_name()?)
            } else {
                None
            };
            let on = if self.match_kw("ON") {
                Some(self.parse_expr()?)
            } else {
                None
            };
            joins.push(JoinClause {
                is_left,
                source,
                alias,
                on,
            });
        }

        let where_clause = if self.match_kw("WHERE") {
            Some(self.parse_expr()?)
        } else {
            None
        };

        let mut group_by = Vec::new();
        if self.match_kw("GROUP") {
            self.expect_kw("BY")?;
            loop {
                group_by.push(self.parse_expr()?);
                if matches!(self.peek(), SqlTok::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
        }

        let having = if self.match_kw("HAVING") {
            Some(self.parse_expr()?)
        } else {
            None
        };

        let mut order_by = Vec::new();
        if self.match_kw("ORDER") {
            self.expect_kw("BY")?;
            loop {
                let expr = self.parse_expr()?;
                let desc = if self.match_kw("DESC") {
                    true
                } else {
                    self.match_kw("ASC");
                    false
                };
                order_by.push(OrderByItem { expr, desc });
                if matches!(self.peek(), SqlTok::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
        }

        let limit = if self.match_kw("LIMIT") {
            Some(self.parse_usize()?)
        } else {
            None
        };

        let offset = if self.match_kw("OFFSET") {
            Some(self.parse_usize()?)
        } else {
            None
        };

        Ok(SelectStmt {
            distinct,
            top,
            items,
            from,
            joins,
            where_clause,
            group_by,
            having,
            order_by,
            limit,
            offset,
        })
    }

    fn parse_create_table(&mut self) -> Result<SqlStmt, String> {
        self.expect_kw("CREATE")?;
        // Optional COLUMN / ROW table modifier in SAP HANA Cloud
        self.match_kw("COLUMN");
        self.match_kw("ROW");
        self.expect_kw("TABLE")?;
        let if_not_exists = if self.match_kw("IF") {
            self.expect_kw("NOT")?;
            self.expect_kw("EXISTS")?;
            true
        } else {
            false
        };
        let name = self.parse_ident_name()?;
        if !matches!(self.advance(), SqlTok::LParen) {
            return Err("Expected '(' in CREATE TABLE".to_owned());
        }
        let mut columns = Vec::new();
        while !matches!(self.peek(), SqlTok::RParen | SqlTok::Eof) {
            if self.check_kw("PRIMARY") || self.check_kw("CONSTRAINT") || self.check_kw("UNIQUE") {
                // Skip table constraint until next comma at depth 0
                let mut depth = 0usize;
                while !matches!(self.peek(), SqlTok::Eof) {
                    match self.peek() {
                        SqlTok::LParen => {
                            depth += 1;
                            self.advance();
                        }
                        SqlTok::RParen => {
                            if depth == 0 {
                                break;
                            }
                            depth -= 1;
                            self.advance();
                        }
                        SqlTok::Comma if depth == 0 => {
                            self.advance();
                            break;
                        }
                        _ => {
                            self.advance();
                        }
                    }
                }
                continue;
            }
            let col_name = self.parse_ident_name()?;
            columns.push(col_name);
            // Skip type & column constraints until comma or closing ')'
            let mut depth = 0usize;
            while !matches!(self.peek(), SqlTok::Eof) {
                match self.peek() {
                    SqlTok::LParen => {
                        depth += 1;
                        self.advance();
                    }
                    SqlTok::RParen => {
                        if depth == 0 {
                            break;
                        }
                        depth -= 1;
                        self.advance();
                    }
                    SqlTok::Comma if depth == 0 => {
                        self.advance();
                        break;
                    }
                    _ => {
                        self.advance();
                    }
                }
            }
        }
        if matches!(self.peek(), SqlTok::RParen) {
            self.advance();
        }
        Ok(SqlStmt::CreateTable {
            name,
            if_not_exists,
            columns,
        })
    }

    fn parse_drop_table(&mut self) -> Result<SqlStmt, String> {
        self.expect_kw("DROP")?;
        self.expect_kw("TABLE")?;
        let if_exists = if self.match_kw("IF") {
            self.expect_kw("EXISTS")?;
            true
        } else {
            false
        };
        let name = self.parse_ident_name()?;
        Ok(SqlStmt::DropTable { name, if_exists })
    }

    fn parse_insert(&mut self) -> Result<SqlStmt, String> {
        self.expect_kw("INSERT")?;
        self.expect_kw("INTO")?;
        let table = self.parse_ident_name()?;
        let columns = if matches!(self.peek(), SqlTok::LParen) {
            self.advance();
            let mut cols = Vec::new();
            while !matches!(self.peek(), SqlTok::RParen | SqlTok::Eof) {
                cols.push(self.parse_ident_name()?);
                if matches!(self.peek(), SqlTok::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            if !matches!(self.advance(), SqlTok::RParen) {
                return Err("Expected ')' after INSERT column list".to_owned());
            }
            Some(cols)
        } else {
            None
        };
        self.expect_kw("VALUES")?;
        let mut values = Vec::new();
        loop {
            if !matches!(self.advance(), SqlTok::LParen) {
                return Err("Expected '(' in VALUES clause".to_owned());
            }
            let mut row = Vec::new();
            while !matches!(self.peek(), SqlTok::RParen | SqlTok::Eof) {
                row.push(self.parse_expr()?);
                if matches!(self.peek(), SqlTok::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            if !matches!(self.advance(), SqlTok::RParen) {
                return Err("Expected ')' after VALUES row".to_owned());
            }
            values.push(row);
            if matches!(self.peek(), SqlTok::Comma) {
                self.advance();
            } else {
                break;
            }
        }
        Ok(SqlStmt::Insert {
            table,
            columns,
            values,
        })
    }

    fn parse_update(&mut self) -> Result<SqlStmt, String> {
        self.expect_kw("UPDATE")?;
        let table = self.parse_ident_name()?;
        self.expect_kw("SET")?;
        let mut assignments = Vec::new();
        loop {
            let col = self.parse_ident_name()?;
            if !matches!(self.advance(), SqlTok::Eq) {
                return Err("Expected '=' in UPDATE SET".to_owned());
            }
            let val = self.parse_expr()?;
            assignments.push((col, val));
            if matches!(self.peek(), SqlTok::Comma) {
                self.advance();
            } else {
                break;
            }
        }
        let where_clause = if self.match_kw("WHERE") {
            Some(self.parse_expr()?)
        } else {
            None
        };
        Ok(SqlStmt::Update {
            table,
            assignments,
            where_clause,
        })
    }

    fn parse_delete(&mut self) -> Result<SqlStmt, String> {
        self.expect_kw("DELETE")?;
        self.expect_kw("FROM")?;
        let table = self.parse_ident_name()?;
        let where_clause = if self.match_kw("WHERE") {
            Some(self.parse_expr()?)
        } else {
            None
        };
        Ok(SqlStmt::Delete {
            table,
            where_clause,
        })
    }

    fn parse_expr(&mut self) -> Result<SqlExpr, String> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<SqlExpr, String> {
        let mut left = self.parse_and()?;
        while self.match_kw("OR") {
            let right = self.parse_and()?;
            left = SqlExpr::Binary {
                left: Box::new(left),
                op: SqlBinOp::Or,
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<SqlExpr, String> {
        let mut left = self.parse_not()?;
        while self.match_kw("AND") {
            let right = self.parse_not()?;
            left = SqlExpr::Binary {
                left: Box::new(left),
                op: SqlBinOp::And,
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<SqlExpr, String> {
        if self.match_kw("NOT") {
            let operand = self.parse_not()?;
            return Ok(SqlExpr::Unary {
                op: SqlUnaryOp::Not,
                operand: Box::new(operand),
            });
        }
        self.parse_comparison()
    }

    fn parse_comparison(&mut self) -> Result<SqlExpr, String> {
        let left = self.parse_add()?;

        if self.match_kw("IS") {
            let negated = self.match_kw("NOT");
            self.expect_kw("NULL")?;
            return Ok(SqlExpr::IsNull {
                expr: Box::new(left),
                negated,
            });
        }

        let negated = self.match_kw("NOT");
        if self.match_kw("IN") {
            if !matches!(self.advance(), SqlTok::LParen) {
                return Err("Expected '(' after IN".to_owned());
            }
            let mut list = Vec::new();
            while !matches!(self.peek(), SqlTok::RParen | SqlTok::Eof) {
                list.push(self.parse_expr()?);
                if matches!(self.peek(), SqlTok::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            if !matches!(self.advance(), SqlTok::RParen) {
                return Err("Expected ')' after IN list".to_owned());
            }
            return Ok(SqlExpr::InList {
                expr: Box::new(left),
                list,
                negated,
            });
        }
        if self.match_kw("BETWEEN") {
            let low = self.parse_add()?;
            self.expect_kw("AND")?;
            let high = self.parse_add()?;
            return Ok(SqlExpr::Between {
                expr: Box::new(left),
                low: Box::new(low),
                high: Box::new(high),
                negated,
            });
        }
        if self.match_kw("LIKE") || self.match_kw("ILIKE") {
            let right = self.parse_add()?;
            let cmp = SqlExpr::Binary {
                left: Box::new(left),
                op: SqlBinOp::Like {
                    case_insensitive: true,
                },
                right: Box::new(right),
            };
            return Ok(if negated {
                SqlExpr::Unary {
                    op: SqlUnaryOp::Not,
                    operand: Box::new(cmp),
                }
            } else {
                cmp
            });
        }
        if negated {
            return Err("Unexpected 'NOT' in SQL comparison".to_owned());
        }

        let op = match self.peek() {
            SqlTok::Eq => Some(SqlBinOp::Eq),
            SqlTok::NotEq => Some(SqlBinOp::NotEq),
            SqlTok::Lt => Some(SqlBinOp::Lt),
            SqlTok::LtEq => Some(SqlBinOp::LtEq),
            SqlTok::Gt => Some(SqlBinOp::Gt),
            SqlTok::GtEq => Some(SqlBinOp::GtEq),
            _ => None,
        };
        if let Some(op) = op {
            self.advance();
            let right = self.parse_add()?;
            return Ok(SqlExpr::Binary {
                left: Box::new(left),
                op,
                right: Box::new(right),
            });
        }

        Ok(left)
    }

    fn parse_add(&mut self) -> Result<SqlExpr, String> {
        let mut left = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                SqlTok::Plus => SqlBinOp::Add,
                SqlTok::Minus => SqlBinOp::Sub,
                SqlTok::Concat => SqlBinOp::Concat,
                _ => break,
            };
            self.advance();
            let right = self.parse_mul()?;
            left = SqlExpr::Binary {
                left: Box::new(left),
                op,
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_mul(&mut self) -> Result<SqlExpr, String> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                SqlTok::Star => SqlBinOp::Mul,
                SqlTok::Slash => SqlBinOp::Div,
                SqlTok::Percent => SqlBinOp::Mod,
                _ => break,
            };
            self.advance();
            let right = self.parse_unary()?;
            left = SqlExpr::Binary {
                left: Box::new(left),
                op,
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<SqlExpr, String> {
        if matches!(self.peek(), SqlTok::Minus) {
            self.advance();
            return Ok(SqlExpr::Unary {
                op: SqlUnaryOp::Neg,
                operand: Box::new(self.parse_unary()?),
            });
        }
        if matches!(self.peek(), SqlTok::Plus) {
            self.advance();
            return self.parse_unary();
        }
        self.parse_atom()
    }

    fn parse_atom(&mut self) -> Result<SqlExpr, String> {
        match self.peek().clone() {
            SqlTok::Param => {
                self.advance();
                Ok(SqlExpr::Literal(self.next_param()?))
            }
            SqlTok::Str(s) => {
                self.advance();
                Ok(SqlExpr::Literal(SqlValue::Str(s)))
            }
            SqlTok::Number(n) => {
                self.advance();
                if n.contains('.') {
                    let f: f64 = n.parse().map_err(|_| format!("Invalid SQL float '{n}'"))?;
                    Ok(SqlExpr::Literal(SqlValue::Float(f)))
                } else {
                    let i: i64 = n
                        .parse()
                        .map_err(|_| format!("Invalid SQL integer '{n}'"))?;
                    Ok(SqlExpr::Literal(SqlValue::Int(i)))
                }
            }
            SqlTok::Star => {
                self.advance();
                Ok(SqlExpr::Wildcard)
            }
            SqlTok::LParen => {
                self.advance();
                let e = self.parse_expr()?;
                if !matches!(self.advance(), SqlTok::RParen) {
                    return Err("Expected ')' in SQL expression".to_owned());
                }
                Ok(e)
            }
            SqlTok::Ident(ref s) if s.eq_ignore_ascii_case("NULL") => {
                self.advance();
                Ok(SqlExpr::Literal(SqlValue::Null))
            }
            SqlTok::Ident(ref s) if s.eq_ignore_ascii_case("TRUE") => {
                self.advance();
                Ok(SqlExpr::Literal(SqlValue::Bool(true)))
            }
            SqlTok::Ident(ref s) if s.eq_ignore_ascii_case("FALSE") => {
                self.advance();
                Ok(SqlExpr::Literal(SqlValue::Bool(false)))
            }
            SqlTok::Ident(ref s) if s.eq_ignore_ascii_case("CASE") => {
                self.advance();
                let mut whens = Vec::new();
                while self.match_kw("WHEN") {
                    let c = self.parse_expr()?;
                    self.expect_kw("THEN")?;
                    let t = self.parse_expr()?;
                    whens.push((c, t));
                }
                let else_expr = if self.match_kw("ELSE") {
                    Some(Box::new(self.parse_expr()?))
                } else {
                    None
                };
                self.expect_kw("END")?;
                Ok(SqlExpr::Case { whens, else_expr })
            }
            SqlTok::Ident(name) | SqlTok::QuotedIdent(name) => {
                self.advance();
                if matches!(self.peek(), SqlTok::LParen) {
                    self.advance();
                    // Handle CAST(expr AS type)
                    if name.eq_ignore_ascii_case("CAST") {
                        let inner = self.parse_expr()?;
                        if self.match_kw("AS") {
                            let _ty = self.parse_ident_name()?;
                            if matches!(self.peek(), SqlTok::LParen) {
                                while !matches!(self.peek(), SqlTok::RParen | SqlTok::Eof) {
                                    self.advance();
                                }
                                self.advance();
                            }
                        }
                        if !matches!(self.advance(), SqlTok::RParen) {
                            return Err("Expected ')' after CAST".to_owned());
                        }
                        return Ok(SqlExpr::Func {
                            name: "CAST".to_owned(),
                            args: vec![inner],
                        });
                    }
                    let mut args = Vec::new();
                    while !matches!(self.peek(), SqlTok::RParen | SqlTok::Eof) {
                        args.push(self.parse_expr()?);
                        if matches!(self.peek(), SqlTok::Comma) {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                    if !matches!(self.advance(), SqlTok::RParen) {
                        return Err(format!("Expected ')' after function '{name}'"));
                    }
                    Ok(SqlExpr::Func { name, args })
                } else if matches!(self.peek(), SqlTok::Dot) {
                    self.advance();
                    let col = match self.advance() {
                        SqlTok::Ident(s) | SqlTok::QuotedIdent(s) => s,
                        other => return Err(format!("Expected column after '.', found {other:?}")),
                    };
                    Ok(SqlExpr::Column(format!("{name}.{col}")))
                } else {
                    Ok(SqlExpr::Column(name))
                }
            }
            other => Err(format!("Unexpected token {other:?} in SQL expression")),
        }
    }
}

fn is_clause_kw(s: &str) -> bool {
    matches!(
        s.to_ascii_uppercase().as_str(),
        "FROM"
            | "WHERE"
            | "GROUP"
            | "HAVING"
            | "ORDER"
            | "LIMIT"
            | "OFFSET"
            | "JOIN"
            | "LEFT"
            | "RIGHT"
            | "INNER"
            | "OUTER"
            | "ON"
            | "AND"
            | "OR"
            | "ASC"
            | "DESC"
            | "UNION"
            | "SET"
            | "VALUES"
    )
}

fn titanic_seed_tables() -> Vec<SeedTable> {
    let columns: Vec<String> = [
        "PASSENGER_ID",
        "SURVIVED",
        "PCLASS",
        "SEX",
        "AGE",
        "SIBSP",
        "PARCH",
        "FARE",
        "EMBARKED",
    ]
    .into_iter()
    .map(ToOwned::to_owned)
    .collect();

    // (id, survived, pclass, sex, age, sibsp, parch, fare, embarked)
    type TitanicRow = (
        i64,
        i64,
        i64,
        &'static str,
        Option<f64>,
        i64,
        i64,
        f64,
        &'static str,
    );
    let specs: [TitanicRow; 20] = [
        (1, 0, 3, "male", Some(22.0), 1, 0, 7.25, "S"),
        (2, 1, 1, "female", Some(38.0), 1, 0, 71.28, "C"),
        (3, 1, 3, "female", Some(26.0), 0, 0, 7.92, "S"),
        (4, 1, 1, "female", Some(35.0), 1, 0, 53.10, "S"),
        (5, 0, 3, "male", Some(35.0), 0, 0, 8.05, "S"),
        (6, 0, 3, "male", None, 0, 0, 8.46, "Q"),
        (7, 0, 1, "male", Some(54.0), 0, 0, 51.86, "S"),
        (8, 0, 3, "male", Some(2.0), 3, 1, 21.08, "S"),
        (9, 1, 3, "female", Some(27.0), 0, 2, 11.13, "S"),
        (10, 1, 2, "female", Some(14.0), 1, 0, 30.07, "C"),
        (11, 1, 1, "female", Some(58.0), 0, 0, 82.17, "C"),
        (12, 0, 3, "male", Some(20.0), 0, 0, 7.89, "S"),
        (13, 0, 3, "male", Some(39.0), 1, 5, 31.28, "S"),
        (14, 1, 2, "female", Some(29.0), 0, 0, 26.00, "S"),
        (15, 0, 3, "male", None, 0, 0, 7.75, "Q"),
        (16, 1, 1, "female", Some(42.0), 0, 1, 91.08, "C"),
        (17, 0, 2, "male", Some(34.0), 0, 0, 13.00, "S"),
        (18, 1, 1, "female", Some(24.0), 0, 0, 79.20, "C"),
        (19, 0, 3, "male", Some(28.0), 0, 0, 7.90, "S"),
        (20, 1, 1, "female", Some(31.0), 1, 0, 113.28, "C"),
    ];

    let build_rows = |impute_age: bool| -> Vec<BTreeMap<String, JsonValue>> {
        specs
            .iter()
            .map(
                |&(id, survived, pclass, sex, age, sibsp, parch, fare, embarked)| {
                    let mut row = BTreeMap::new();
                    row.insert("PASSENGER_ID".to_owned(), serde_json::json!(id));
                    row.insert("SURVIVED".to_owned(), serde_json::json!(survived));
                    row.insert("PCLASS".to_owned(), serde_json::json!(pclass));
                    row.insert("SEX".to_owned(), serde_json::json!(sex));
                    let age_val = match (age, impute_age) {
                        (Some(a), _) => serde_json::json!(a),
                        (None, true) => serde_json::json!(29.5),
                        (None, false) => JsonValue::Null,
                    };
                    row.insert("AGE".to_owned(), age_val);
                    row.insert("SIBSP".to_owned(), serde_json::json!(sibsp));
                    row.insert("PARCH".to_owned(), serde_json::json!(parch));
                    row.insert("FARE".to_owned(), serde_json::json!(fare));
                    row.insert("EMBARKED".to_owned(), serde_json::json!(embarked));
                    row
                },
            )
            .collect()
    };

    vec![
        SeedTable {
            name: "TITANIC.DATA_LABELED".to_owned(),
            columns: columns.clone(),
            rows: build_rows(false),
        },
        SeedTable {
            name: "DATA_LABELED_FE".to_owned(),
            columns,
            rows: build_rows(true),
        },
    ]
}
