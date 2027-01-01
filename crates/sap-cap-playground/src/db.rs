//! In-Memory Relational + CQL Engine for the pure-Rust SAP CAP Playground.

use crate::cds_parser::{
    CdsBinOp, CdsEntity, CdsExpr, CdsModel, CdsUnaryOp, CdsViewDef, annotation_get,
    parse_cds_expr_str,
};
use crate::hdb_artifacts::{HdbArtifact, parse_hdb_artifacts};
use sap_playground_core::{
    MAX_DB_TABLE_ROWS, SandboxError, WorkspaceFile, bookshop_seed_tables, cosine_similarity,
    l2_distance,
};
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
    pub locale: Option<String>,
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
    /// Native SAP HANA Cloud `.hdbview` and `.hdbcalculationview` artifacts keyed by lowercase name.
    hdb_artifacts: BTreeMap<String, HdbArtifact>,
    /// All workspace files normalized with forward slashes (for multi-file JS imports & TextLoader).
    workspace_files: BTreeMap<String, String>,
    /// Deterministic counter for auto-generated IDs on INSERT.
    next_id_seq: u64,
}

impl CapDatabase {
    pub fn from_workspace(files: &[WorkspaceFile], model: &CdsModel) -> Result<Self, DbError> {
        let mut workspace_files = BTreeMap::new();
        for f in files {
            let norm = f
                .name
                .replace('\\', "/")
                .trim_start_matches("./")
                .to_owned();
            workspace_files.insert(norm, f.content.clone());
        }
        let mut db = Self {
            tables: BTreeMap::new(),
            aliases: BTreeMap::new(),
            hdb_artifacts: BTreeMap::new(),
            workspace_files,
            next_id_seq: 1,
        };

        // 0. Parse native SAP HANA Cloud `.hdbview` & `.hdbcalculationview` artifacts
        for art in parse_hdb_artifacts(files) {
            let key = art.name.to_ascii_lowercase();
            db.hdb_artifacts.insert(key, art);
        }

        // 1. Register empty tables for all concrete entities in the CDS model
        for ent in model.entities.values() {
            if ent.projection_on.is_some() || ent.is_view || ent.is_external_persistence() {
                continue;
            }
            db.register_model_entity(ent);
        }
        // Also register service entities (aliasing projections to their base table)
        for svc in model.services.values() {
            for ent in &svc.entities {
                if ent.is_view || ent.is_external_persistence() {
                    continue;
                }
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

    pub fn workspace_files(&self) -> &BTreeMap<String, String> {
        &self.workspace_files
    }

    pub fn find_workspace_file(&self, candidate: &str) -> Option<(&str, &str)> {
        let norm = candidate
            .replace('\\', "/")
            .trim_start_matches("./")
            .trim_start_matches('/')
            .to_owned();
        if let Some((k, v)) = self.workspace_files.get_key_value(&norm) {
            return Some((k.as_str(), v.as_str()));
        }
        self.workspace_files
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(&norm))
            .map(|(k, v)| (k.as_str(), v.as_str()))
    }

    fn register_model_entity(&mut self, ent: &CdsEntity) -> String {
        let canon = ent.short_name.to_ascii_lowercase();
        let cols: Vec<String> = ent
            .fields
            .iter()
            .filter(|f| !f.is_many && !f.is_virtual)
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
        let sql_name = ent.name.replace('.', "_").to_ascii_lowercase();
        self.aliases
            .insert(ent.name.to_ascii_lowercase(), canon.clone());
        self.aliases
            .insert(ent.short_name.to_ascii_lowercase(), canon.clone());
        self.aliases.insert(sql_name.clone(), canon.clone());

        if ent.has_localized_fields() {
            let texts_canon = format!("{canon}_texts");
            let mut tcols = vec!["locale".to_owned()];
            for f in &ent.fields {
                if f.is_key && !f.is_many && !f.is_virtual {
                    tcols.push(f.foreign_key_col().unwrap_or_else(|| f.name.clone()));
                }
            }
            for f in &ent.fields {
                if f.is_localized && !f.is_virtual {
                    tcols.push(f.name.clone());
                }
            }
            self.tables
                .entry(texts_canon.clone())
                .or_insert_with(|| TableData {
                    name: format!("{}_texts", ent.short_name),
                    qualified_name: format!("{}.texts", ent.name),
                    columns: tcols,
                    rows: Vec::new(),
                });
            self.aliases.insert(
                format!("{}.texts", ent.name.to_ascii_lowercase()),
                texts_canon.clone(),
            );
            self.aliases.insert(
                format!("{}_texts", ent.name.to_ascii_lowercase()),
                texts_canon.clone(),
            );
            self.aliases
                .insert(format!("{canon}.texts"), texts_canon.clone());
            self.aliases
                .insert(format!("{sql_name}_texts"), texts_canon);
        }
        canon
    }

    pub fn hdb_artifacts(&self) -> &BTreeMap<String, HdbArtifact> {
        &self.hdb_artifacts
    }

    pub fn resolve_key(&self, entity_name: &str) -> Option<String> {
        let lower = entity_name.trim().trim_matches('"').to_ascii_lowercase();
        if self.tables.contains_key(&lower) {
            return Some(lower);
        }
        if let Some(canon) = self.aliases.get(&lower) {
            return Some(canon.clone());
        }
        let underscored = lower.replace('.', "_");
        if let Some(canon) = self.aliases.get(&underscored) {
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
        if let Some(short_us) = underscored.rsplit('_').next()
            && !underscored.ends_with("_texts")
        {
            if self.tables.contains_key(short_us) {
                return Some(short_us.to_owned());
            }
            if let Some(canon) = self.aliases.get(short_us) {
                return Some(canon.clone());
            }
        }
        None
    }

    fn resolve_hdb_artifact(
        &self,
        entity_name: &str,
        cds_entity: Option<&CdsEntity>,
    ) -> Option<&HdbArtifact> {
        let mut candidates = Vec::new();
        if let Some(ent) = cds_entity {
            if let Some(pname) =
                annotation_get(&ent.annotations, "cds.persistence.name").and_then(Value::as_str)
            {
                candidates.push(pname.to_ascii_lowercase());
            }
            candidates.push(ent.name.to_ascii_lowercase());
            candidates.push(ent.name.replace('.', "_").to_ascii_lowercase());
            candidates.push(ent.short_name.to_ascii_lowercase());
            if let Some(proj) = &ent.projection_on {
                candidates.push(proj.to_ascii_lowercase());
                candidates.push(proj.replace('.', "_").to_ascii_lowercase());
                if let Some(pshort) = proj.rsplit('.').next() {
                    candidates.push(pshort.to_ascii_lowercase());
                }
            }
        }
        let lower = entity_name.trim().trim_matches('"').to_ascii_lowercase();
        candidates.push(lower.clone());
        candidates.push(lower.replace('.', "_"));
        if let Some(short) = lower.rsplit('.').next() {
            candidates.push(short.to_owned());
        }

        for cand in candidates {
            if let Some(art) = self.hdb_artifacts.get(&cand) {
                return Some(art);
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

    /// Execute a CQL `SELECT` with optional filter, expand, orderBy, offset, limit,
    /// localized text overlay, computed columns (`COSINE_SIMILARITY`), CDS Views, and
    /// native SAP HANA Cloud `.hdbview`/`.hdbcalculationview` evaluation.
    pub fn select(
        &self,
        entity_name: &str,
        model: &CdsModel,
        query: &CqlSelect,
    ) -> Result<Vec<BTreeMap<String, Value>>, DbError> {
        let cds_entity = model.find_entity(entity_name);

        // Determine raw source rows: CDS View -> HDB Artifact -> Physical Table
        let (base_rows, resolved_entity) = if let Some(ent) = cds_entity
            && let Some(vd) = &ent.view_def
        {
            (self.evaluate_view_def(vd, model, 0)?, Some(ent))
        } else if let Some(art) = self.resolve_hdb_artifact(entity_name, cds_entity) {
            let vd = art.to_cds_view_def();
            (self.evaluate_view_def(&vd, model, 0)?, cds_entity)
        } else {
            let key = self
                .resolve_key(entity_name)
                .ok_or_else(|| DbError::TableNotFound(entity_name.to_owned()))?;
            let table = &self.tables[&key];
            let ent = cds_entity.or_else(|| model.find_entity(&table.name));
            (table.rows.clone(), ent)
        };

        // Parse any computed columns in `query.columns` (e.g. `COSINE_SIMILARITY(embedding, [...]) as score`)
        let parsed_computed_cols: Vec<(String, Option<CdsExpr>)> = query
            .columns
            .iter()
            .map(|raw| parse_cql_column_spec(raw))
            .collect();

        // Expand before filtering if filter references navigation paths (e.g. author/name)
        let needs_pre_expand = query.filter.as_ref().is_some_and(filter_has_nav_path);

        let mut rows: Vec<BTreeMap<String, Value>> = Vec::new();
        for mut row in base_rows {
            if let (Some(loc), Some(ent)) = (query.locale.as_deref(), resolved_entity)
                && ent.has_localized_fields()
            {
                self.overlay_localized_texts(&mut row, ent, loc);
            }
            if needs_pre_expand {
                self.expand_all_single_associations(&mut row, resolved_entity, model);
            }
            // Compute any expression columns before filter/orderBy so callers can sort or filter by alias
            for (alias, expr_opt) in &parsed_computed_cols {
                if let Some(expr) = expr_opt {
                    let val = evaluate_cds_expr(expr, &row);
                    row.insert(alias.clone(), val);
                }
            }
            if let Some(filter) = &query.filter
                && !eval_filter(filter, &row)
            {
                continue;
            }
            if !query.expand.is_empty() {
                for nav in &query.expand {
                    self.expand_nav(&mut row, nav, resolved_entity, model);
                }
            }
            rows.push(row);
        }

        // OrderBy (supports both plain field names and expression strings like `COSINE_SIMILARITY(...)`)
        if !query.order_by.is_empty() {
            let ob_exprs: Vec<(Option<CdsExpr>, &OrderBy)> = query
                .order_by
                .iter()
                .map(|ob| {
                    let expr = if ob.field.contains('(') {
                        parse_cds_expr_str(&ob.field)
                    } else {
                        None
                    };
                    (expr, ob)
                })
                .collect();

            rows.sort_by(|a, b| {
                for (expr_opt, ob) in &ob_exprs {
                    let ord = if let Some(expr) = expr_opt {
                        let va = evaluate_cds_expr(expr, a);
                        let vb = evaluate_cds_expr(expr, b);
                        compare_values(Some(&va), Some(&vb))
                    } else {
                        let va = get_field_ci(a, &ob.field);
                        let vb = get_field_ci(b, &ob.field);
                        compare_values(va, vb)
                    };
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

        // Column projection ($select / CQL .columns)
        if !query.columns.is_empty() {
            let mut keep: BTreeSet<String> = parsed_computed_cols
                .iter()
                .map(|(alias, _)| alias.to_ascii_lowercase())
                .collect();
            for nav in &query.expand {
                keep.insert(nav.split('/').next().unwrap_or(nav).to_ascii_lowercase());
            }
            if !keep.contains("*") && !keep.contains(".*") {
                for row in &mut sliced {
                    row.retain(|k, _| keep.contains(&k.to_ascii_lowercase()));
                }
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
        let q = CqlSelect {
            filter: filter.cloned(),
            ..CqlSelect::default()
        };
        Ok(self.select(entity_name, model, &q)?.len())
    }

    fn overlay_localized_texts(
        &self,
        row: &mut BTreeMap<String, Value>,
        ent: &CdsEntity,
        locale: &str,
    ) {
        let base_name = ent.projection_on.as_deref().unwrap_or(&ent.name);
        let base_short = base_name.rsplit('.').next().unwrap_or(base_name);
        let texts_key = self
            .resolve_key(&format!("{base_name}_texts"))
            .or_else(|| self.resolve_key(&format!("{base_short}_texts")))
            .or_else(|| self.resolve_key(&format!("{}_texts", ent.short_name)));
        let Some(tkey) = texts_key else {
            return;
        };
        let Some(texts_table) = self.tables.get(&tkey) else {
            return;
        };

        let key_cols: Vec<String> = ent
            .fields
            .iter()
            .filter(|f| f.is_key && !f.is_many && !f.is_virtual)
            .map(|f| f.foreign_key_col().unwrap_or_else(|| f.name.clone()))
            .collect();
        if key_cols.is_empty() {
            return;
        }

        let norm_loc = locale.trim().to_ascii_lowercase();
        let primary_lang = norm_loc.split(['-', '_']).next().unwrap_or(&norm_loc);

        let matches_keys = |trow: &BTreeMap<String, Value>| -> bool {
            key_cols.iter().all(|kc| {
                let rv = get_field_ci(row, kc);
                let tv = get_field_ci(trow, kc);
                match (rv, tv) {
                    (Some(a), Some(b)) => values_equal(a, b),
                    _ => false,
                }
            })
        };

        // Prefer exact locale match (`de-DE`), fall back to primary language (`de`)
        let matched = texts_table
            .rows
            .iter()
            .find(|trow| {
                matches_keys(trow)
                    && get_field_ci(trow, "locale")
                        .and_then(Value::as_str)
                        .is_some_and(|l| l.eq_ignore_ascii_case(&norm_loc))
            })
            .or_else(|| {
                texts_table.rows.iter().find(|trow| {
                    matches_keys(trow)
                        && get_field_ci(trow, "locale")
                            .and_then(Value::as_str)
                            .is_some_and(|l| {
                                l.split(['-', '_'])
                                    .next()
                                    .unwrap_or(l)
                                    .eq_ignore_ascii_case(primary_lang)
                            })
                })
            });

        if let Some(trow) = matched {
            for f in &ent.fields {
                if f.is_localized
                    && let Some(val) = get_field_ci(trow, &f.name)
                    && !val.is_null()
                {
                    row.insert(f.name.clone(), val.clone());
                }
            }
        }
    }

    fn evaluate_view_def(
        &self,
        vd: &CdsViewDef,
        model: &CdsModel,
        depth: usize,
    ) -> Result<Vec<BTreeMap<String, Value>>, DbError> {
        if depth > 8 {
            return Ok(Vec::new());
        }
        let src_ent = model.find_entity(&vd.source);
        let raw_source_rows = if let Some(se) = src_ent
            && let Some(svd) = &se.view_def
        {
            self.evaluate_view_def(svd, model, depth + 1)?
        } else if let Some(art) = self.resolve_hdb_artifact(&vd.source, src_ent) {
            self.evaluate_view_def(&art.to_cds_view_def(), model, depth + 1)?
        } else {
            let key = self
                .resolve_key(&vd.source)
                .ok_or_else(|| DbError::TableNotFound(vd.source.clone()))?;
            self.tables[&key].rows.clone()
        };

        let src_alias = vd.source_alias.as_deref();
        let needs_assoc_expand = view_needs_assoc_expand(vd, src_alias);

        // 1. Pre-expand associations if view references association path expressions (e.g. author.name)
        //    and apply `WHERE` filter.
        let mut filtered: Vec<BTreeMap<String, Value>> = Vec::new();
        for mut row in raw_source_rows {
            if needs_assoc_expand {
                self.expand_all_single_associations(&mut row, src_ent, model);
            }
            if let Some(w) = &vd.where_expr
                && !cds_val_truthy(&evaluate_cds_expr_with_alias(w, &row, src_alias))
            {
                continue;
            }
            filtered.push(row);
        }

        // 2. Check if grouped / aggregated
        let has_agg =
            !vd.group_by.is_empty() || vd.columns.iter().any(|c| expr_has_aggregate(&c.expr));

        if has_agg {
            let mut groups: Vec<(String, Vec<BTreeMap<String, Value>>)> = Vec::new();
            let mut group_idx: BTreeMap<String, usize> = BTreeMap::new();

            if vd.group_by.is_empty() {
                groups.push(("__all__".to_owned(), filtered));
            } else {
                for row in filtered {
                    let gkey = vd
                        .group_by
                        .iter()
                        .map(|gb| {
                            let path = strip_source_alias_str(gb, src_alias);
                            value_to_string(get_field_ci(&row, path))
                        })
                        .collect::<Vec<_>>()
                        .join("\u{1f}");
                    if let Some(&idx) = group_idx.get(&gkey) {
                        groups[idx].1.push(row);
                    } else {
                        let idx = groups.len();
                        group_idx.insert(gkey.clone(), idx);
                        groups.push((gkey, vec![row]));
                    }
                }
            }

            let mut result_rows = Vec::with_capacity(groups.len());
            for (_gkey, grows) in groups {
                if grows.is_empty() && !vd.group_by.is_empty() {
                    continue;
                }
                let mut out_row = BTreeMap::new();
                for col in &vd.columns {
                    let val = evaluate_cds_expr_on_group(&col.expr, &grows, src_alias);
                    out_row.insert(col.alias.clone(), val);
                }
                if let Some(having) = &vd.having_expr {
                    // Evaluate HAVING against both aggregated output aliases and group expressions
                    let hv = evaluate_having_expr(having, &out_row, &grows, src_alias);
                    if !cds_val_truthy(&hv) {
                        continue;
                    }
                }
                result_rows.push(out_row);
            }
            return Ok(result_rows);
        }

        // 3. Non-aggregated row projection
        let mut out_rows = Vec::with_capacity(filtered.len());
        for row in filtered {
            let mut out_row = if vd.select_all {
                let mut base = row.clone();
                for ex in &vd.excluding {
                    base.retain(|k, _| !k.eq_ignore_ascii_case(ex));
                }
                base
            } else {
                BTreeMap::new()
            };
            for col in &vd.columns {
                let val = evaluate_cds_expr_with_alias(&col.expr, &row, src_alias);
                out_row.insert(col.alias.clone(), val);
            }
            out_rows.push(out_row);
        }
        Ok(out_rows)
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
            | "currency" | "country" | "language" | "vector" => {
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

// ---------------------------------------------------------------------------
// CDS View & CQL Expression Evaluator (including `COSINE_SIMILARITY`)
// ---------------------------------------------------------------------------

/// Parse a `Vector(n)` column value from either a JSON array of numbers or a string like `[0.1, 0.2, ...]`.
pub fn parse_vector_value(val: &Value) -> Option<Vec<f64>> {
    match val {
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(as_f64(item)?);
            }
            Some(out)
        }
        Value::String(s) => {
            let trimmed = s.trim();
            if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(trimmed) {
                return parse_vector_value(&Value::Array(arr));
            }
            let inner = trimmed
                .strip_prefix('[')
                .and_then(|x| x.strip_suffix(']'))
                .unwrap_or(trimmed);
            let mut out = Vec::new();
            for part in inner.split(',') {
                let p = part.trim();
                if p.is_empty() {
                    continue;
                }
                out.push(p.parse::<f64>().ok()?);
            }
            if out.is_empty() { None } else { Some(out) }
        }
        _ => None,
    }
}

fn parse_cql_column_spec(raw: &str) -> (String, Option<CdsExpr>) {
    let trimmed = raw.trim();
    if !trimmed.contains('(')
        && !trimmed.contains(' ')
        && !trimmed.contains('+')
        && !trimmed.contains('-')
        && !trimmed.contains('*')
        && !trimmed.contains('/')
    {
        return (trimmed.to_owned(), None);
    }
    // Check for `<expr> as <alias>` (case-insensitive ` as `)
    let upper = trimmed.to_ascii_uppercase();
    let (expr_str, alias) = if let Some(pos) = find_last_as_keyword(&upper) {
        (
            trimmed[..pos].trim(),
            trimmed[pos + 2..].trim().trim_matches('"').to_owned(),
        )
    } else {
        (trimmed, trimmed.to_owned())
    };
    let expr = parse_cds_expr_str(expr_str);
    (alias, expr)
}

fn find_last_as_keyword(upper: &str) -> Option<usize> {
    let bytes = upper.as_bytes();
    let mut depth = 0usize;
    let mut in_single = false;
    let mut last = None;
    for i in 0..bytes.len() {
        match bytes[i] {
            b'\'' => in_single = !in_single,
            b'(' if !in_single => depth += 1,
            b')' if !in_single => depth = depth.saturating_sub(1),
            b'A' if !in_single && depth == 0 && upper[i..].starts_with("AS") => {
                let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
                let after_ok = i + 2 >= bytes.len() || !bytes[i + 2].is_ascii_alphanumeric();
                if before_ok && after_ok {
                    last = Some(i);
                }
            }
            _ => {}
        }
    }
    last
}

fn strip_source_alias_str<'a>(path: &'a str, src_alias: Option<&str>) -> &'a str {
    if let Some(al) = src_alias
        && let Some((head, rest)) = path.split_once('.')
        && head.eq_ignore_ascii_case(al)
    {
        return rest;
    }
    path
}

fn view_needs_assoc_expand(vd: &CdsViewDef, src_alias: Option<&str>) -> bool {
    if vd
        .columns
        .iter()
        .any(|c| expr_has_assoc_path(&c.expr, src_alias))
    {
        return true;
    }
    if vd
        .where_expr
        .as_ref()
        .is_some_and(|w| expr_has_assoc_path(w, src_alias))
    {
        return true;
    }
    if vd
        .having_expr
        .as_ref()
        .is_some_and(|h| expr_has_assoc_path(h, src_alias))
    {
        return true;
    }
    vd.group_by
        .iter()
        .any(|g| strip_source_alias_str(g, src_alias).contains('.'))
}

fn expr_has_assoc_path(expr: &CdsExpr, src_alias: Option<&str>) -> bool {
    match expr {
        CdsExpr::Path(parts) => {
            let effective_len = if src_alias
                .is_some_and(|a| parts.first().is_some_and(|p| p.eq_ignore_ascii_case(a)))
            {
                parts.len().saturating_sub(1)
            } else {
                parts.len()
            };
            effective_len >= 2
        }
        CdsExpr::Binary { left, right, .. } => {
            expr_has_assoc_path(left, src_alias) || expr_has_assoc_path(right, src_alias)
        }
        CdsExpr::Unary { expr, .. } => expr_has_assoc_path(expr, src_alias),
        CdsExpr::Case {
            whens, else_expr, ..
        } => {
            whens.iter().any(|(c, v)| {
                expr_has_assoc_path(c, src_alias) || expr_has_assoc_path(v, src_alias)
            }) || else_expr
                .as_deref()
                .is_some_and(|e| expr_has_assoc_path(e, src_alias))
        }
        CdsExpr::Aggregate { arg, .. } => arg
            .as_deref()
            .is_some_and(|a| expr_has_assoc_path(a, src_alias)),
        CdsExpr::Call { args, .. } => args.iter().any(|a| expr_has_assoc_path(a, src_alias)),
        CdsExpr::Literal(_) => false,
    }
}

fn expr_has_aggregate(expr: &CdsExpr) -> bool {
    match expr {
        CdsExpr::Aggregate { .. } => true,
        CdsExpr::Binary { left, right, .. } => {
            expr_has_aggregate(left) || expr_has_aggregate(right)
        }
        CdsExpr::Unary { expr, .. } => expr_has_aggregate(expr),
        CdsExpr::Case {
            whens, else_expr, ..
        } => {
            whens
                .iter()
                .any(|(c, v)| expr_has_aggregate(c) || expr_has_aggregate(v))
                || else_expr.as_deref().is_some_and(expr_has_aggregate)
        }
        CdsExpr::Call { args, .. } => args.iter().any(expr_has_aggregate),
        CdsExpr::Literal(_) | CdsExpr::Path(_) => false,
    }
}

pub fn evaluate_cds_expr(expr: &CdsExpr, row: &BTreeMap<String, Value>) -> Value {
    evaluate_cds_expr_with_alias(expr, row, None)
}

fn evaluate_cds_expr_with_alias(
    expr: &CdsExpr,
    row: &BTreeMap<String, Value>,
    src_alias: Option<&str>,
) -> Value {
    match expr {
        CdsExpr::Literal(v) => v.clone(),
        CdsExpr::Path(parts) => {
            let effective = if src_alias
                .is_some_and(|a| parts.first().is_some_and(|p| p.eq_ignore_ascii_case(a)))
                && parts.len() > 1
            {
                &parts[1..]
            } else {
                parts.as_slice()
            };
            let joined = effective.join(".");
            get_field_ci(row, &joined).cloned().unwrap_or(Value::Null)
        }
        CdsExpr::Unary { op, expr } => {
            let v = evaluate_cds_expr_with_alias(expr, row, src_alias);
            match op {
                CdsUnaryOp::Neg => number_value(-as_f64(&v).unwrap_or(0.0)),
                CdsUnaryOp::Not => Value::Bool(!cds_val_truthy(&v)),
            }
        }
        CdsExpr::Binary { op, left, right } => {
            match op {
                CdsBinOp::And => {
                    let lv = evaluate_cds_expr_with_alias(left, row, src_alias);
                    if !cds_val_truthy(&lv) {
                        return Value::Bool(false);
                    }
                    let rv = evaluate_cds_expr_with_alias(right, row, src_alias);
                    return Value::Bool(cds_val_truthy(&rv));
                }
                CdsBinOp::Or => {
                    let lv = evaluate_cds_expr_with_alias(left, row, src_alias);
                    if cds_val_truthy(&lv) {
                        return Value::Bool(true);
                    }
                    let rv = evaluate_cds_expr_with_alias(right, row, src_alias);
                    return Value::Bool(cds_val_truthy(&rv));
                }
                _ => {}
            }
            let lv = evaluate_cds_expr_with_alias(left, row, src_alias);
            let rv = evaluate_cds_expr_with_alias(right, row, src_alias);
            eval_cds_binop(*op, &lv, &rv)
        }
        CdsExpr::Case { whens, else_expr } => {
            for (cond, val_expr) in whens {
                let cv = evaluate_cds_expr_with_alias(cond, row, src_alias);
                if cds_val_truthy(&cv) {
                    return evaluate_cds_expr_with_alias(val_expr, row, src_alias);
                }
            }
            if let Some(el) = else_expr {
                evaluate_cds_expr_with_alias(el, row, src_alias)
            } else {
                Value::Null
            }
        }
        CdsExpr::Aggregate { func, arg } => {
            let single_group = [row.clone()];
            eval_aggregate(func, arg.as_deref(), &single_group, src_alias)
        }
        CdsExpr::Call { name, args } => {
            let eval_args: Vec<Value> = args
                .iter()
                .map(|a| evaluate_cds_expr_with_alias(a, row, src_alias))
                .collect();
            eval_cds_function(name, &eval_args)
        }
    }
}

fn evaluate_cds_expr_on_group(
    expr: &CdsExpr,
    rows: &[BTreeMap<String, Value>],
    src_alias: Option<&str>,
) -> Value {
    match expr {
        CdsExpr::Aggregate { func, arg } => eval_aggregate(func, arg.as_deref(), rows, src_alias),
        CdsExpr::Binary { op, left, right } => {
            let lv = evaluate_cds_expr_on_group(left, rows, src_alias);
            let rv = evaluate_cds_expr_on_group(right, rows, src_alias);
            eval_cds_binop(*op, &lv, &rv)
        }
        CdsExpr::Unary { op, expr } => {
            let v = evaluate_cds_expr_on_group(expr, rows, src_alias);
            match op {
                CdsUnaryOp::Neg => number_value(-as_f64(&v).unwrap_or(0.0)),
                CdsUnaryOp::Not => Value::Bool(!cds_val_truthy(&v)),
            }
        }
        CdsExpr::Case { whens, else_expr } => {
            for (cond, val_expr) in whens {
                let cv = evaluate_cds_expr_on_group(cond, rows, src_alias);
                if cds_val_truthy(&cv) {
                    return evaluate_cds_expr_on_group(val_expr, rows, src_alias);
                }
            }
            if let Some(el) = else_expr {
                evaluate_cds_expr_on_group(el, rows, src_alias)
            } else {
                Value::Null
            }
        }
        CdsExpr::Call { name, args } => {
            let eval_args: Vec<Value> = args
                .iter()
                .map(|a| evaluate_cds_expr_on_group(a, rows, src_alias))
                .collect();
            eval_cds_function(name, &eval_args)
        }
        other => rows
            .first()
            .map(|r| evaluate_cds_expr_with_alias(other, r, src_alias))
            .unwrap_or(Value::Null),
    }
}

fn evaluate_having_expr(
    expr: &CdsExpr,
    agg_row: &BTreeMap<String, Value>,
    grows: &[BTreeMap<String, Value>],
    src_alias: Option<&str>,
) -> Value {
    match expr {
        CdsExpr::Path(parts) if parts.len() == 1 => {
            if let Some(v) = get_field_ci(agg_row, &parts[0]) {
                return v.clone();
            }
            evaluate_cds_expr_on_group(expr, grows, src_alias)
        }
        CdsExpr::Binary { op, left, right } => {
            let lv = evaluate_having_expr(left, agg_row, grows, src_alias);
            let rv = evaluate_having_expr(right, agg_row, grows, src_alias);
            eval_cds_binop(*op, &lv, &rv)
        }
        CdsExpr::Unary { op, expr } => {
            let v = evaluate_having_expr(expr, agg_row, grows, src_alias);
            match op {
                CdsUnaryOp::Neg => number_value(-as_f64(&v).unwrap_or(0.0)),
                CdsUnaryOp::Not => Value::Bool(!cds_val_truthy(&v)),
            }
        }
        other => evaluate_cds_expr_on_group(other, grows, src_alias),
    }
}

fn eval_aggregate(
    func: &str,
    arg: Option<&CdsExpr>,
    rows: &[BTreeMap<String, Value>],
    src_alias: Option<&str>,
) -> Value {
    match func {
        "count" => {
            if let Some(a) = arg {
                let c = rows
                    .iter()
                    .filter(|r| !evaluate_cds_expr_with_alias(a, r, src_alias).is_null())
                    .count();
                json!(c as i64)
            } else {
                json!(rows.len() as i64)
            }
        }
        "sum" => {
            let Some(a) = arg else {
                return json!(0);
            };
            let mut sum = 0.0;
            let mut any = false;
            for r in rows {
                if let Some(n) = as_f64(&evaluate_cds_expr_with_alias(a, r, src_alias)) {
                    sum += n;
                    any = true;
                }
            }
            if any { number_value(sum) } else { json!(0) }
        }
        "avg" => {
            let Some(a) = arg else {
                return Value::Null;
            };
            let mut sum = 0.0;
            let mut cnt = 0usize;
            for r in rows {
                if let Some(n) = as_f64(&evaluate_cds_expr_with_alias(a, r, src_alias)) {
                    sum += n;
                    cnt += 1;
                }
            }
            if cnt > 0 {
                number_value(sum / cnt as f64)
            } else {
                Value::Null
            }
        }
        "min" => {
            let Some(a) = arg else {
                return Value::Null;
            };
            let mut best: Option<Value> = None;
            for r in rows {
                let v = evaluate_cds_expr_with_alias(a, r, src_alias);
                if v.is_null() {
                    continue;
                }
                if best
                    .as_ref()
                    .is_none_or(|cur| compare_values(Some(&v), Some(cur)) == Ordering::Less)
                {
                    best = Some(v);
                }
            }
            best.unwrap_or(Value::Null)
        }
        "max" => {
            let Some(a) = arg else {
                return Value::Null;
            };
            let mut best: Option<Value> = None;
            for r in rows {
                let v = evaluate_cds_expr_with_alias(a, r, src_alias);
                if v.is_null() {
                    continue;
                }
                if best
                    .as_ref()
                    .is_none_or(|cur| compare_values(Some(&v), Some(cur)) == Ordering::Greater)
                {
                    best = Some(v);
                }
            }
            best.unwrap_or(Value::Null)
        }
        _ => Value::Null,
    }
}

fn eval_cds_binop(op: CdsBinOp, lv: &Value, rv: &Value) -> Value {
    match op {
        CdsBinOp::Add => number_value(as_f64(lv).unwrap_or(0.0) + as_f64(rv).unwrap_or(0.0)),
        CdsBinOp::Sub => number_value(as_f64(lv).unwrap_or(0.0) - as_f64(rv).unwrap_or(0.0)),
        CdsBinOp::Mul => number_value(as_f64(lv).unwrap_or(0.0) * as_f64(rv).unwrap_or(0.0)),
        CdsBinOp::Div => {
            let denom = as_f64(rv).unwrap_or(0.0);
            if denom.abs() < 1e-12 {
                Value::Null
            } else {
                number_value(as_f64(lv).unwrap_or(0.0) / denom)
            }
        }
        CdsBinOp::Mod => {
            let denom = as_f64(rv).unwrap_or(0.0);
            if denom.abs() < 1e-12 {
                Value::Null
            } else {
                number_value(as_f64(lv).unwrap_or(0.0) % denom)
            }
        }
        CdsBinOp::Concat => Value::String(format!(
            "{}{}",
            value_to_string(Some(lv)),
            value_to_string(Some(rv))
        )),
        CdsBinOp::Eq => Value::Bool(values_equal(lv, rv)),
        CdsBinOp::Ne => Value::Bool(!values_equal(lv, rv)),
        CdsBinOp::Lt => Value::Bool(compare_values(Some(lv), Some(rv)) == Ordering::Less),
        CdsBinOp::Le => Value::Bool(matches!(
            compare_values(Some(lv), Some(rv)),
            Ordering::Less | Ordering::Equal
        )),
        CdsBinOp::Gt => Value::Bool(compare_values(Some(lv), Some(rv)) == Ordering::Greater),
        CdsBinOp::Ge => Value::Bool(matches!(
            compare_values(Some(lv), Some(rv)),
            Ordering::Greater | Ordering::Equal
        )),
        CdsBinOp::And => Value::Bool(cds_val_truthy(lv) && cds_val_truthy(rv)),
        CdsBinOp::Or => Value::Bool(cds_val_truthy(lv) || cds_val_truthy(rv)),
    }
}

fn eval_cds_function(name: &str, args: &[Value]) -> Value {
    match name.to_ascii_lowercase().as_str() {
        "cosine_similarity" => {
            let Some(a) = args.first().and_then(parse_vector_value) else {
                return json!(0.0);
            };
            let Some(b) = args.get(1).and_then(parse_vector_value) else {
                return json!(0.0);
            };
            number_value(cosine_similarity(&a, &b))
        }
        "l2distance" | "l2_distance" => {
            let Some(a) = args.first().and_then(parse_vector_value) else {
                return json!(0.0);
            };
            let Some(b) = args.get(1).and_then(parse_vector_value) else {
                return json!(0.0);
            };
            number_value(l2_distance(&a, &b))
        }
        "coalesce" => args
            .iter()
            .find(|v| !v.is_null())
            .cloned()
            .unwrap_or(Value::Null),
        "lower" => Value::String(value_to_string(args.first()).to_lowercase()),
        "upper" => Value::String(value_to_string(args.first()).to_uppercase()),
        "length" => json!(value_to_string(args.first()).chars().count() as i64),
        "concat" => Value::String(
            args.iter()
                .map(|a| value_to_string(Some(a)))
                .collect::<Vec<_>>()
                .join(""),
        ),
        "round" => {
            let n = args.first().and_then(as_f64).unwrap_or(0.0);
            let digits = args.get(1).and_then(as_f64).unwrap_or(0.0) as i32;
            let factor = 10_f64.powi(digits);
            number_value((n * factor).round() / factor)
        }
        "abs" => number_value(args.first().and_then(as_f64).unwrap_or(0.0).abs()),
        _ => Value::Null,
    }
}

fn cds_val_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}
