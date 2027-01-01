//! In-Memory Relational + CQL Engine for the pure-Rust SAP CAP Playground.

use crate::cds_parser::{CdsEntity, CdsModel};
use sap_playground_core::{MAX_DB_TABLE_ROWS, SandboxError, WorkspaceFile, bookshop_seed_tables};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DbError {
    #[error("Entity or table '{0}' not found in CAP database")]
    TableNotFound(String),
    #[error("{0}")]
    Sandbox(#[from] SandboxError),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableData {
    pub name: String,
    pub qualified_name: String,
    pub columns: Vec<String>,
    pub rows: Vec<BTreeMap<String, Value>>,
}

#[derive(Debug, Clone)]
pub enum FilterExpr {
    Eq(String, Value),
    Ne(String, Value),
    Gt(String, Value),
    Ge(String, Value),
    Lt(String, Value),
    Le(String, Value),
    Contains(String, String),
    StartsWith(String, String),
    EndsWith(String, String),
    Search(String),
    And(Box<FilterExpr>, Box<FilterExpr>),
    Or(Box<FilterExpr>, Box<FilterExpr>),
    Not(Box<FilterExpr>),
    MapMatch(BTreeMap<String, Value>),
}

#[derive(Debug, Clone)]
pub struct OrderBy {
    pub field: String,
    pub descending: bool,
}

#[derive(Debug, Clone, Default)]
pub struct CqlSelect {
    pub filter: Option<FilterExpr>,
    pub columns: Vec<String>,
    pub order_by: Vec<OrderBy>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
    pub expand: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum UpdateOp {
    Set(Value),
    Add(f64),
    Sub(f64),
}

#[derive(Debug, Clone, Default)]
pub struct CapDatabase {
    /// Keyed by canonical lowercase short name (e.g. "books") or table name.
    tables: BTreeMap<String, TableData>,
    /// Alias map (lowercase qualified name / projection name -> canonical key in `tables`).
    aliases: BTreeMap<String, String>,
    /// Deterministic counter for auto-generated IDs on INSERT.
    next_id_seq: u64,
}

impl CapDatabase {
    pub fn from_workspace(files: &[WorkspaceFile], model: &CdsModel) -> Result<Self, DbError> {
        let mut db = Self {
            tables: BTreeMap::new(),
            aliases: BTreeMap::new(),
            next_id_seq: 1,
        };

        // 1. Register empty tables for all concrete entities in the CDS model
        for ent in model.entities.values() {
            if ent.projection_on.is_some() {
                continue;
            }
            db.register_model_entity(ent);
        }
        // Also register service entities (aliasing projections to their base table)
        for svc in model.services.values() {
            for ent in &svc.entities {
                let svc_qual = format!("{}.{}", svc.name, ent.short_name).to_ascii_lowercase();
                if let Some(base_name) = &ent.projection_on
                    && let Some(canon) = db.resolve_key(base_name)
                {
                    db.aliases.insert(svc_qual, canon.clone());
                    db.aliases
                        .entry(ent.short_name.to_ascii_lowercase())
                        .or_insert(canon);
                    continue;
                }
                let canon = db.register_model_entity(ent);
                db.aliases.insert(svc_qual, canon);
            }
        }

        // 2. Load any workspace CSV files (`db/data/*-Books.csv`, `db/data/Books.csv`, etc.)
        let mut csv_loaded_keys: BTreeSet<String> = BTreeSet::new();
        for file in files {
            if !file.name.to_ascii_lowercase().ends_with(".csv") {
                continue;
            }
            if let Some((canon_key, cols, rows)) = parse_csv_file(file, model, &db)? {
                let entry = db
                    .tables
                    .entry(canon_key.clone())
                    .or_insert_with(|| TableData {
                        name: cols_table_display_name(&file.name),
                        qualified_name: cols_table_display_name(&file.name),
                        columns: cols.clone(),
                        rows: Vec::new(),
                    });
                if entry.columns.is_empty() {
                    entry.columns = cols;
                } else {
                    for c in cols {
                        if !entry.columns.contains(&c) {
                            entry.columns.push(c);
                        }
                    }
                }
                if rows.len() > MAX_DB_TABLE_ROWS {
                    return Err(DbError::Sandbox(SandboxError::DbRowLimit(
                        entry.name.clone(),
                    )));
                }
                entry.rows = rows;
                csv_loaded_keys.insert(canon_key);
            }
        }

        // 3. Seed Bookshop tables from `bookshop_seed_tables()` whenever not overridden by CSV
        for seed in bookshop_seed_tables() {
            let key = db
                .resolve_key(&seed.name)
                .unwrap_or_else(|| seed.name.to_ascii_lowercase());
            if csv_loaded_keys.contains(&key) {
                continue;
            }
            let entry = db.tables.entry(key.clone()).or_insert_with(|| TableData {
                name: seed.name.clone(),
                qualified_name: seed.name.clone(),
                columns: seed.columns.clone(),
                rows: Vec::new(),
            });
            if entry.rows.is_empty() {
                if entry.columns.is_empty() {
                    entry.columns = seed.columns;
                } else {
                    for c in seed.columns {
                        if !entry.columns.contains(&c) {
                            entry.columns.push(c);
                        }
                    }
                }
                entry.rows = seed.rows;
            }
            db.aliases
                .entry(seed.name.to_ascii_lowercase())
                .or_insert(key);
        }

        Ok(db)
    }

    fn register_model_entity(&mut self, ent: &CdsEntity) -> String {
        let canon = ent.short_name.to_ascii_lowercase();
        let cols: Vec<String> = ent
            .fields
            .iter()
            .filter(|f| !f.is_many)
            .map(|f| f.foreign_key_col().unwrap_or_else(|| f.name.clone()))
            .collect();
        self.tables
            .entry(canon.clone())
            .or_insert_with(|| TableData {
                name: ent.short_name.clone(),
                qualified_name: ent.name.clone(),
                columns: cols,
                rows: Vec::new(),
            });
        self.aliases
            .insert(ent.name.to_ascii_lowercase(), canon.clone());
        self.aliases
            .insert(ent.short_name.to_ascii_lowercase(), canon.clone());
        canon
    }

    pub fn resolve_key(&self, entity_name: &str) -> Option<String> {
        let lower = entity_name.trim().to_ascii_lowercase();
        if self.tables.contains_key(&lower) {
            return Some(lower);
        }
        if let Some(canon) = self.aliases.get(&lower) {
            return Some(canon.clone());
        }
        if let Some(short) = lower.rsplit('.').next() {
            if self.tables.contains_key(short) {
                return Some(short.to_owned());
            }
            if let Some(canon) = self.aliases.get(short) {
                return Some(canon.clone());
            }
        }
        None
    }

    pub fn get_table(&self, entity_name: &str) -> Option<&TableData> {
        let key = self.resolve_key(entity_name)?;
        self.tables.get(&key)
    }

    pub fn tables_snapshot(&self) -> BTreeMap<String, Vec<BTreeMap<String, Value>>> {
        self.tables
            .values()
            .map(|t| (t.name.clone(), t.rows.clone()))
            .collect()
    }

    /// Execute a CQL `SELECT` with optional filter, expand, orderBy, offset, limit, and column projection.
    pub fn select(
        &self,
        entity_name: &str,
        model: &CdsModel,
        query: &CqlSelect,
    ) -> Result<Vec<BTreeMap<String, Value>>, DbError> {
        let key = self
            .resolve_key(entity_name)
            .ok_or_else(|| DbError::TableNotFound(entity_name.to_owned()))?;
        let table = &self.tables[&key];
        let cds_entity = model
            .find_entity(entity_name)
            .or_else(|| model.find_entity(&table.name));

        // Expand before filtering if filter references navigation paths (e.g. author/name)
        let needs_pre_expand = query.filter.as_ref().is_some_and(filter_has_nav_path);

        let mut rows: Vec<BTreeMap<String, Value>> = Vec::new();
        for raw_row in &table.rows {
            let mut row = raw_row.clone();
            if needs_pre_expand {
                self.expand_all_single_associations(&mut row, cds_entity, model);
            }
            if let Some(filter) = &query.filter
                && !eval_filter(filter, &row)
            {
                continue;
            }
            if !query.expand.is_empty() {
                for nav in &query.expand {
                    self.expand_nav(&mut row, nav, cds_entity, model);
                }
            }
            rows.push(row);
        }

        // OrderBy
        if !query.order_by.is_empty() {
            rows.sort_by(|a, b| {
                for ob in &query.order_by {
                    let va = get_field_ci(a, &ob.field);
                    let vb = get_field_ci(b, &ob.field);
                    let ord = compare_values(va, vb);
                    if ord != Ordering::Equal {
                        return if ob.descending { ord.reverse() } else { ord };
                    }
                }
                Ordering::Equal
            });
        }

        // Offset ($skip) & Limit ($top)
        let start = query.offset.unwrap_or(0);
        if start >= rows.len() {
            return Ok(Vec::new());
        }
        let mut sliced = rows.split_off(start);
        if let Some(limit) = query.limit {
            sliced.truncate(limit);
        }

        // Column projection ($select)
        if !query.columns.is_empty() {
            let mut keep: BTreeSet<String> = query
                .columns
                .iter()
                .map(|c| c.to_ascii_lowercase())
                .collect();
            for nav in &query.expand {
                keep.insert(nav.split('/').next().unwrap_or(nav).to_ascii_lowercase());
            }
            for row in &mut sliced {
                row.retain(|k, _| keep.contains(&k.to_ascii_lowercase()));
            }
        }

        Ok(sliced)
    }

    /// Count matching rows prior to `$top` / `$skip`.
    pub fn count(
        &self,
        entity_name: &str,
        model: &CdsModel,
        filter: Option<&FilterExpr>,
    ) -> Result<usize, DbError> {
        let key = self
            .resolve_key(entity_name)
            .ok_or_else(|| DbError::TableNotFound(entity_name.to_owned()))?;
        let table = &self.tables[&key];
        let cds_entity = model
            .find_entity(entity_name)
            .or_else(|| model.find_entity(&table.name));
        let needs_pre_expand = filter.is_some_and(filter_has_nav_path);

        let mut count = 0usize;
        for raw_row in &table.rows {
            if let Some(f) = filter {
                if needs_pre_expand {
                    let mut row = raw_row.clone();
                    self.expand_all_single_associations(&mut row, cds_entity, model);
                    if eval_filter(f, &row) {
                        count += 1;
                    }
                } else if eval_filter(f, raw_row) {
                    count += 1;
                }
            } else {
                count += 1;
            }
        }
        Ok(count)
    }

    /// Insert one or more rows into `entity_name`, enforcing `MAX_DB_TABLE_ROWS` and applying CDS defaults.
    pub fn insert(
        &mut self,
        entity_name: &str,
        model: &CdsModel,
        new_rows: Vec<BTreeMap<String, Value>>,
        user: &str,
        date: &str,
    ) -> Result<Vec<BTreeMap<String, Value>>, DbError> {
        let key = match self.resolve_key(entity_name) {
            Some(k) => k,
            None => {
                // Auto-create table if entity wasn't registered yet
                let short = entity_name.rsplit('.').next().unwrap_or(entity_name);
                let canon = short.to_ascii_lowercase();
                self.tables.insert(
                    canon.clone(),
                    TableData {
                        name: short.to_owned(),
                        qualified_name: entity_name.to_owned(),
                        columns: Vec::new(),
                        rows: Vec::new(),
                    },
                );
                self.aliases
                    .insert(entity_name.to_ascii_lowercase(), canon.clone());
                canon
            }
        };

        let cds_entity = model.find_entity(entity_name).cloned();
        let current_len = self.tables[&key].rows.len();
        if current_len + new_rows.len() > MAX_DB_TABLE_ROWS {
            return Err(DbError::Sandbox(SandboxError::DbRowLimit(
                self.tables[&key].name.clone(),
            )));
        }

        let mut inserted = Vec::with_capacity(new_rows.len());
        for mut row in new_rows {
            // Apply defaults and auto-generated keys from CDS entity
            if let Some(ent) = &cds_entity {
                for field in &ent.fields {
                    if field.is_many {
                        continue;
                    }
                    let col = field
                        .foreign_key_col()
                        .unwrap_or_else(|| field.name.clone());
                    let missing =
                        !row.contains_key(&col) || matches!(row.get(&col), Some(Value::Null));
                    if missing {
                        if let Some(dv) = &field.default_value {
                            row.insert(col.clone(), dv.clone());
                        } else if field.is_key && col.eq_ignore_ascii_case("ID") {
                            let seq = self.next_id_seq;
                            self.next_id_seq += 1;
                            if field.type_name.eq_ignore_ascii_case("UUID") {
                                row.insert(
                                    col.clone(),
                                    json!(format!("00000000-0000-4000-8000-{seq:012}")),
                                );
                            } else if field.type_name.eq_ignore_ascii_case("Integer")
                                || field.type_name.eq_ignore_ascii_case("Integer64")
                            {
                                let next_num = self.next_numeric_id(&key);
                                row.insert(col.clone(), json!(next_num));
                            } else {
                                row.insert(col.clone(), json!(format!("id-{seq:04}")));
                            }
                        } else if col == "createdAt" || col == "modifiedAt" {
                            row.insert(col.clone(), json!(format!("{date}T00:00:00.000Z")));
                        } else if col == "createdBy" || col == "modifiedBy" {
                            row.insert(col.clone(), json!(user));
                        }
                    }
                }
            } else if !row.contains_key("ID") {
                let seq = self.next_id_seq;
                self.next_id_seq += 1;
                row.insert("ID".to_owned(), json!(format!("id-{seq:04}")));
            }

            let table = self.tables.get_mut(&key).unwrap();
            for k in row.keys() {
                if !table.columns.contains(k) {
                    table.columns.push(k.clone());
                }
            }
            table.rows.push(row.clone());
            inserted.push(row);
        }

        Ok(inserted)
    }

    fn next_numeric_id(&self, table_key: &str) -> i64 {
        let max_existing = self
            .tables
            .get(table_key)
            .map(|t| {
                t.rows
                    .iter()
                    .filter_map(|r| r.get("ID").and_then(Value::as_i64))
                    .max()
                    .unwrap_or(1000)
            })
            .unwrap_or(1000);
        max_existing + 1
    }

    /// Update matching rows with `Set`, `Add` (`+=`), or `Sub` (`-=`) operations.
    pub fn update(
        &mut self,
        entity_name: &str,
        filter: Option<&FilterExpr>,
        patch: &BTreeMap<String, UpdateOp>,
    ) -> Result<usize, DbError> {
        let key = self
            .resolve_key(entity_name)
            .ok_or_else(|| DbError::TableNotFound(entity_name.to_owned()))?;
        let table = self.tables.get_mut(&key).unwrap();
        let mut updated = 0usize;

        for row in &mut table.rows {
            if let Some(f) = filter
                && !eval_filter(f, row)
            {
                continue;
            }
            for (field, op) in patch {
                // Match existing key casing if present
                let target_col = row
                    .keys()
                    .find(|k| k.eq_ignore_ascii_case(field))
                    .cloned()
                    .unwrap_or_else(|| field.clone());
                match op {
                    UpdateOp::Set(v) => {
                        row.insert(target_col, v.clone());
                    }
                    UpdateOp::Add(delta) => {
                        let cur = row.get(&target_col).and_then(as_f64).unwrap_or(0.0);
                        row.insert(target_col, number_value(cur + delta));
                    }
                    UpdateOp::Sub(delta) => {
                        let cur = row.get(&target_col).and_then(as_f64).unwrap_or(0.0);
                        row.insert(target_col, number_value(cur - delta));
                    }
                }
            }
            updated += 1;
        }
        Ok(updated)
    }

    /// Delete matching rows and return the number of deleted rows.
    pub fn delete(
        &mut self,
        entity_name: &str,
        filter: Option<&FilterExpr>,
    ) -> Result<usize, DbError> {
        let key = self
            .resolve_key(entity_name)
            .ok_or_else(|| DbError::TableNotFound(entity_name.to_owned()))?;
        let table = self.tables.get_mut(&key).unwrap();
        let before = table.rows.len();
        if let Some(f) = filter {
            table.rows.retain(|row| !eval_filter(f, row));
        } else {
            table.rows.clear();
        }
        Ok(before - table.rows.len())
    }

    fn expand_all_single_associations(
        &self,
        row: &mut BTreeMap<String, Value>,
        cds_entity: Option<&CdsEntity>,
        model: &CdsModel,
    ) {
        if let Some(ent) = cds_entity {
            for field in &ent.fields {
                if field.is_association_or_composition() && !field.is_many {
                    self.expand_nav(row, &field.name, Some(ent), model);
                }
            }
        }
    }

    fn expand_nav(
        &self,
        row: &mut BTreeMap<String, Value>,
        nav_expr: &str,
        cds_entity: Option<&CdsEntity>,
        model: &CdsModel,
    ) {
        // Support `author` or `author($select=...)` -> strip nested parens for nav name
        let clean_nav = nav_expr.split('(').next().unwrap_or(nav_expr).trim();
        let (head, rest) = match clean_nav.split_once('/') {
            Some((h, r)) => (h.trim(), Some(r.trim())),
            None => (clean_nav, None),
        };

        // Check CDS field definition first
        if let Some(ent) = cds_entity
            && let Some(field) = ent
                .fields
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(head))
            && let Some(target_name) = &field.target
            && let Some(target_key) = self.resolve_key(target_name)
            && let Some(target_table) = self.tables.get(&target_key)
        {
            let target_ent = model.find_entity(target_name);
            if field.is_many {
                // Determine child FK column from `on` condition (e.g. `items.parent = $self` -> `parent_ID`)
                let child_fk = infer_many_child_fk(field.on_condition.as_deref(), &ent.short_name);
                let parent_id = get_field_ci(row, "ID").cloned();
                let mut children = Vec::new();
                if let Some(pid) = parent_id {
                    for crow in &target_table.rows {
                        let cval = get_field_ci(crow, &child_fk)
                            .or_else(|| get_field_ci(crow, &format!("{child_fk}_ID")));
                        if cval.is_some_and(|v| values_equal(v, &pid)) {
                            let mut cloned = crow.clone();
                            if let Some(sub) = rest {
                                self.expand_nav(&mut cloned, sub, target_ent, model);
                            }
                            children.push(Value::Object(cloned.into_iter().collect()));
                        }
                    }
                }
                row.insert(field.name.clone(), Value::Array(children));
                return;
            } else {
                let fk_col = field
                    .foreign_key_col()
                    .unwrap_or_else(|| format!("{}_ID", field.name));
                let target_pk = target_ent
                    .and_then(|te| te.fields.iter().find(|f| f.is_key))
                    .map(|f| f.name.as_str())
                    .unwrap_or(if fk_col.ends_with("_code") {
                        "code"
                    } else {
                        "ID"
                    });
                let fk_val = get_field_ci(row, &fk_col).cloned();
                let matched = fk_val.and_then(|fv| {
                    target_table.rows.iter().find(|trow| {
                        get_field_ci(trow, target_pk).is_some_and(|tv| values_equal(tv, &fv))
                    })
                });
                if let Some(m) = matched {
                    let mut cloned = m.clone();
                    if let Some(sub) = rest {
                        self.expand_nav(&mut cloned, sub, target_ent, model);
                    }
                    row.insert(
                        field.name.clone(),
                        Value::Object(cloned.into_iter().collect()),
                    );
                } else {
                    row.insert(field.name.clone(), Value::Null);
                }
                return;
            }
        }

        // Heuristic fallback when entity doesn't declare association explicitly:
        // e.g. `author` -> look up `author_ID` in `Authors` or `Author`
        let fk_col = format!("{head}_ID");
        if let Some(fk_val) = get_field_ci(row, &fk_col).cloned() {
            let candidates = [format!("{head}s"), head.to_owned()];
            for cand in &candidates {
                if let Some(tkey) = self.resolve_key(cand)
                    && let Some(target_table) = self.tables.get(&tkey)
                {
                    let matched = target_table.rows.iter().find(|trow| {
                        get_field_ci(trow, "ID").is_some_and(|tv| values_equal(tv, &fk_val))
                    });
                    if let Some(m) = matched {
                        row.insert(
                            head.to_owned(),
                            Value::Object(m.clone().into_iter().collect()),
                        );
                    } else {
                        row.insert(head.to_owned(), Value::Null);
                    }
                    return;
                }
            }
        }
    }
}

fn infer_many_child_fk(on_cond: Option<&str>, parent_short_name: &str) -> String {
    if let Some(cond) = on_cond {
        // e.g. "items.parent = $self" -> "parent_ID"
        if let Some((lhs, _)) = cond.split_once('=') {
            let attr = lhs.trim().rsplit('.').next().unwrap_or(lhs.trim());
            if attr.ends_with("_ID") {
                return attr.to_owned();
            }
            return format!("{attr}_ID");
        }
    }
    let singular = parent_short_name
        .strip_suffix('s')
        .unwrap_or(parent_short_name)
        .to_ascii_lowercase();
    format!("{singular}_ID")
}

// ---------------------------------------------------------------------------
// CSV Loader
// ---------------------------------------------------------------------------

fn cols_table_display_name(file_name: &str) -> String {
    let base = file_name.rsplit('/').next().unwrap_or(file_name);
    let stem = base
        .strip_suffix(".csv")
        .or_else(|| base.strip_suffix(".CSV"))
        .unwrap_or(base);
    stem.rsplit('-').next().unwrap_or(stem).to_owned()
}

type ParsedCsvTable = (String, Vec<String>, Vec<BTreeMap<String, Value>>);

fn parse_csv_file(
    file: &WorkspaceFile,
    model: &CdsModel,
    db: &CapDatabase,
) -> Result<Option<ParsedCsvTable>, DbError> {
    let mut lines = file.content.lines().filter(|l| !l.trim().is_empty());
    let Some(header_line) = lines.next() else {
        return Ok(None);
    };
    let header_line = header_line.trim_start_matches('\u{feff}');
    let delimiter = if header_line.contains(';') { ';' } else { ',' };
    let headers: Vec<String> = split_csv_line(header_line, delimiter)
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if headers.is_empty() {
        return Ok(None);
    }

    // Resolve target entity from filename: e.g. `db/data/my.bookshop-Books.csv` or `db/data/Books.csv`
    let base = file.name.rsplit('/').next().unwrap_or(&file.name);
    let stem = base
        .strip_suffix(".csv")
        .or_else(|| base.strip_suffix(".CSV"))
        .unwrap_or(base);
    let qualified_guess = stem.replace('-', ".");
    let short_guess = stem.rsplit('-').next().unwrap_or(stem);

    let canon_key = db
        .resolve_key(&qualified_guess)
        .or_else(|| db.resolve_key(short_guess))
        .unwrap_or_else(|| short_guess.to_ascii_lowercase());

    let cds_entity = model
        .find_entity(&qualified_guess)
        .or_else(|| model.find_entity(short_guess));

    let mut rows = Vec::new();
    for line in lines {
        let cells = split_csv_line(line, delimiter);
        let mut row = BTreeMap::new();
        for (i, col) in headers.iter().enumerate() {
            let raw = cells.get(i).map(|s| s.trim()).unwrap_or("");
            let val = parse_csv_cell(raw, col, cds_entity);
            row.insert(col.clone(), val);
        }
        rows.push(row);
        if rows.len() > MAX_DB_TABLE_ROWS {
            return Err(DbError::Sandbox(SandboxError::DbRowLimit(
                short_guess.to_owned(),
            )));
        }
    }

    Ok(Some((canon_key, headers, rows)))
}

fn split_csv_line(line: &str, delimiter: char) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    let mut in_quotes = false;

    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(ch);
            }
        } else if ch == '"' && cur.is_empty() {
            in_quotes = true;
        } else if ch == delimiter {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    fields.push(cur);
    fields
}

fn parse_csv_cell(raw: &str, col: &str, entity: Option<&CdsEntity>) -> Value {
    if raw.is_empty() {
        return Value::Null;
    }
    if let Some(ent) = entity
        && let Some(field) = ent.fields.iter().find(|f| {
            f.name.eq_ignore_ascii_case(col)
                || f.foreign_key_col()
                    .as_deref()
                    .is_some_and(|fk| fk.eq_ignore_ascii_case(col))
        })
    {
        match field.type_name.to_ascii_lowercase().as_str() {
            "string" | "largestring" | "uuid" | "date" | "time" | "datetime" | "timestamp"
            | "currency" | "country" | "language" => {
                return Value::String(raw.to_owned());
            }
            "boolean" => {
                if raw.eq_ignore_ascii_case("true") || raw == "1" {
                    return Value::Bool(true);
                }
                if raw.eq_ignore_ascii_case("false") || raw == "0" {
                    return Value::Bool(false);
                }
            }
            "integer" | "integer64" | "int16" | "uint8" => {
                if let Ok(i) = raw.parse::<i64>() {
                    return json!(i);
                }
            }
            "decimal" | "double" => {
                if let Ok(f) = raw.parse::<f64>() {
                    return number_value(f);
                }
            }
            _ => {}
        }
    }

    // Fallback auto-typing
    if raw.eq_ignore_ascii_case("true") {
        return Value::Bool(true);
    }
    if raw.eq_ignore_ascii_case("false") {
        return Value::Bool(false);
    }
    if let Ok(i) = raw.parse::<i64>() {
        return json!(i);
    }
    if let Ok(f) = raw.parse::<f64>() {
        return number_value(f);
    }
    Value::String(raw.to_owned())
}

// ---------------------------------------------------------------------------
// Filter evaluation & value comparison helpers
// ---------------------------------------------------------------------------

fn filter_has_nav_path(expr: &FilterExpr) -> bool {
    match expr {
        FilterExpr::Eq(f, _)
        | FilterExpr::Ne(f, _)
        | FilterExpr::Gt(f, _)
        | FilterExpr::Ge(f, _)
        | FilterExpr::Lt(f, _)
        | FilterExpr::Le(f, _)
        | FilterExpr::Contains(f, _)
        | FilterExpr::StartsWith(f, _)
        | FilterExpr::EndsWith(f, _) => f.contains('/') || f.contains('.'),
        FilterExpr::And(a, b) | FilterExpr::Or(a, b) => {
            filter_has_nav_path(a) || filter_has_nav_path(b)
        }
        FilterExpr::Not(a) => filter_has_nav_path(a),
        FilterExpr::Search(_) | FilterExpr::MapMatch(_) => false,
    }
}

pub fn eval_filter(expr: &FilterExpr, row: &BTreeMap<String, Value>) -> bool {
    match expr {
        FilterExpr::Eq(field, val) => {
            let rv = get_field_ci(row, field).unwrap_or(&Value::Null);
            values_equal(rv, val)
        }
        FilterExpr::Ne(field, val) => {
            let rv = get_field_ci(row, field).unwrap_or(&Value::Null);
            !values_equal(rv, val)
        }
        FilterExpr::Gt(field, val) => {
            compare_values(get_field_ci(row, field), Some(val)) == Ordering::Greater
        }
        FilterExpr::Ge(field, val) => {
            matches!(
                compare_values(get_field_ci(row, field), Some(val)),
                Ordering::Greater | Ordering::Equal
            )
        }
        FilterExpr::Lt(field, val) => {
            compare_values(get_field_ci(row, field), Some(val)) == Ordering::Less
        }
        FilterExpr::Le(field, val) => {
            matches!(
                compare_values(get_field_ci(row, field), Some(val)),
                Ordering::Less | Ordering::Equal
            )
        }
        FilterExpr::Contains(field, needle) => {
            let hay = value_to_string(get_field_ci(row, field));
            hay.to_ascii_lowercase()
                .contains(&needle.to_ascii_lowercase())
        }
        FilterExpr::StartsWith(field, prefix) => {
            let hay = value_to_string(get_field_ci(row, field));
            hay.to_ascii_lowercase()
                .starts_with(&prefix.to_ascii_lowercase())
        }
        FilterExpr::EndsWith(field, suffix) => {
            let hay = value_to_string(get_field_ci(row, field));
            hay.to_ascii_lowercase()
                .ends_with(&suffix.to_ascii_lowercase())
        }
        FilterExpr::Search(term) => {
            let needle = term.trim().trim_matches('"').to_ascii_lowercase();
            if needle.is_empty() {
                return true;
            }
            row.values().any(|v| match v {
                Value::String(s) => s.to_ascii_lowercase().contains(&needle),
                Value::Number(n) => n.to_string().contains(&needle),
                _ => false,
            })
        }
        FilterExpr::And(a, b) => eval_filter(a, row) && eval_filter(b, row),
        FilterExpr::Or(a, b) => eval_filter(a, row) || eval_filter(b, row),
        FilterExpr::Not(a) => !eval_filter(a, row),
        FilterExpr::MapMatch(map) => map.iter().all(|(k, expected)| {
            let actual = get_field_ci(row, k).unwrap_or(&Value::Null);
            if let Value::Object(ops) = expected {
                ops.iter().all(|(op, operand)| match op.as_str() {
                    "=" | "==" | "eq" => values_equal(actual, operand),
                    "!=" | "<>" | "ne" => !values_equal(actual, operand),
                    ">" | "gt" => compare_values(Some(actual), Some(operand)) == Ordering::Greater,
                    ">=" | "ge" => matches!(
                        compare_values(Some(actual), Some(operand)),
                        Ordering::Greater | Ordering::Equal
                    ),
                    "<" | "lt" => compare_values(Some(actual), Some(operand)) == Ordering::Less,
                    "<=" | "le" => matches!(
                        compare_values(Some(actual), Some(operand)),
                        Ordering::Less | Ordering::Equal
                    ),
                    _ => values_equal(actual, operand),
                })
            } else {
                values_equal(actual, expected)
            }
        }),
    }
}

pub fn get_field_ci<'a>(row: &'a BTreeMap<String, Value>, path: &str) -> Option<&'a Value> {
    let sep = if path.contains('/') { '/' } else { '.' };
    if let Some((head, rest)) = path.split_once(sep) {
        let obj = get_field_ci(row, head)?;
        return get_nested_ci(obj, rest);
    }
    if let Some(v) = row.get(path) {
        return Some(v);
    }
    let lower = path.to_ascii_lowercase();
    row.iter()
        .find(|(k, _)| k.to_ascii_lowercase() == lower)
        .map(|(_, v)| v)
}

fn get_nested_ci<'a>(val: &'a Value, path: &str) -> Option<&'a Value> {
    let Value::Object(map) = val else {
        return None;
    };
    let sep = if path.contains('/') { '/' } else { '.' };
    if let Some((head, rest)) = path.split_once(sep) {
        let next = map.get(head).or_else(|| {
            map.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(head))
                .map(|(_, v)| v)
        })?;
        return get_nested_ci(next, rest);
    }
    map.get(path).or_else(|| {
        map.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(path))
            .map(|(_, v)| v)
    })
}

pub fn values_equal(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => {
            if let (Some(xi), Some(yi)) = (x.as_i64(), y.as_i64()) {
                xi == yi
            } else {
                (x.as_f64().unwrap_or(0.0) - y.as_f64().unwrap_or(0.0)).abs() < 1e-9
            }
        }
        (Value::String(x), Value::String(y)) => x == y,
        // Allow numeric/string key match (e.g. OData key string "201" vs integer 201)
        (Value::Number(n), Value::String(s)) | (Value::String(s), Value::Number(n)) => {
            if let Ok(si) = s.parse::<i64>()
                && let Some(ni) = n.as_i64()
            {
                return si == ni;
            }
            if let Ok(sf) = s.parse::<f64>()
                && let Some(nf) = n.as_f64()
            {
                return (sf - nf).abs() < 1e-9;
            }
            false
        }
        _ => a == b,
    }
}

pub fn compare_values(a: Option<&Value>, b: Option<&Value>) -> Ordering {
    match (a, b) {
        (None | Some(Value::Null), None | Some(Value::Null)) => Ordering::Equal,
        (None | Some(Value::Null), Some(_)) => Ordering::Less,
        (Some(_), None | Some(Value::Null)) => Ordering::Greater,
        (Some(Value::Number(x)), Some(Value::Number(y))) => x
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&y.as_f64().unwrap_or(0.0))
            .unwrap_or(Ordering::Equal),
        (Some(Value::Bool(x)), Some(Value::Bool(y))) => x.cmp(y),
        (Some(x), Some(y)) => value_to_string(Some(x)).cmp(&value_to_string(Some(y))),
    }
}

fn value_to_string(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(other) => other.to_string(),
    }
}

fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse::<f64>().ok(),
        _ => None,
    }
}

pub fn number_value(f: f64) -> Value {
    if f.is_finite() && f.fract().abs() < 1e-12 && f >= i64::MIN as f64 && f <= i64::MAX as f64 {
        json!(f as i64)
    } else {
        let rounded = (f * 1_000_000.0).round() / 1_000_000.0;
        json!(rounded)
    }
}
