//! Native SAP HANA Cloud `.hdbview` SQL and `.hdbcalculationview` XML artifact reader.
//!
//! Allows CAP services annotating entities with `@cds.persistence.exists` or
//! `@cds.persistence.calcview` to query native SAP HANA Cloud views and calculation views
//! directly over OData V4 inside the pure-Rust playground.

use crate::cds_import::{scan_xml_tags, xml_local_name};
use crate::cds_parser::{CdsExpr, CdsViewColumn, CdsViewDef, parse_cds_expr_str};
use sap_playground_core::WorkspaceFile;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HdbArtifactKind {
    View,
    CalculationView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HdbColumn {
    pub name: String,
    pub source_expr: String,
    pub expr: CdsExpr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aggregation: Option<String>,
    #[serde(default)]
    pub is_measure: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HdbJoinMapping {
    pub source_table_hint: String,
    pub source_col: String,
    pub target_col: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HdbJoinSpec {
    pub left_table: String,
    pub right_table: String,
    pub left_col: String,
    pub right_col: String,
    pub join_type: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mappings: Vec<HdbJoinMapping>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HdbProcedure {
    pub name: String,
    pub source_file: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sleep_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub select_sql: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HdbArtifact {
    pub name: String,
    pub kind: HdbArtifactKind,
    pub source_file: String,
    pub source_tables: Vec<String>,
    pub columns: Vec<HdbColumn>,
    #[serde(default)]
    pub select_all: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub where_expr: Option<CdsExpr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join: Option<HdbJoinSpec>,
}

impl HdbArtifact {
    /// Convert this native SAP HANA Cloud artifact into a unified `CdsViewDef`
    /// that can be evaluated live by `CapDatabase`.
    pub fn to_cds_view_def(&self) -> CdsViewDef {
        let source = self.source_tables.first().cloned().unwrap_or_default();
        let has_agg_measure = self
            .columns
            .iter()
            .any(|c| c.aggregation.is_some() || matches!(c.expr, CdsExpr::Aggregate { .. }));

        let mut group_by = self.group_by.clone();
        if has_agg_measure && group_by.is_empty() {
            for col in &self.columns {
                if !col.is_measure && col.aggregation.is_none() {
                    if let CdsExpr::Path(parts) = &col.expr {
                        group_by.push(parts.join("."));
                    } else {
                        group_by.push(col.name.clone());
                    }
                }
            }
        }

        let columns = self
            .columns
            .iter()
            .map(|c| CdsViewColumn {
                expr: c.expr.clone(),
                alias: c.name.clone(),
                is_key: false,
            })
            .collect();

        CdsViewDef {
            source,
            source_alias: None,
            select_all: self.select_all,
            columns,
            excluding: Vec::new(),
            where_expr: self.where_expr.clone(),
            group_by,
            having_expr: None,
            mixin_fields: Vec::new(),
        }
    }
}

/// Parse all `.hdbview` and `.hdbcalculationview` files in the workspace.
pub fn parse_hdb_artifacts(files: &[WorkspaceFile]) -> Vec<HdbArtifact> {
    let mut out = Vec::new();
    for file in files {
        let lower = file.name.to_ascii_lowercase();
        if lower.ends_with(".hdbview") {
            if let Some(art) = parse_hdbview(&file.name, &file.content) {
                out.push(art);
            }
        } else if lower.ends_with(".hdbcalculationview")
            && let Some(art) = parse_hdbcalculationview(&file.name, &file.content)
        {
            out.push(art);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// `.hdbview` SQL Parser
// ---------------------------------------------------------------------------

pub fn parse_hdbview(file_name: &str, sql: &str) -> Option<HdbArtifact> {
    // Strip `--` line comments
    let cleaned: String = sql
        .lines()
        .map(|line| match line.find("--") {
            Some(idx) => &line[..idx],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let trimmed = cleaned.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        return None;
    }

    let upper = trimmed.to_ascii_uppercase();
    let select_pos = find_keyword_ci(&upper, "SELECT")?;

    // Extract view name before `AS SELECT`
    let header = trimmed[..select_pos].trim();
    let view_name = extract_view_name(header).unwrap_or_else(|| file_stem(file_name));

    let after_select = trimmed[select_pos + "SELECT".len()..].trim();
    let after_select_upper = after_select.to_ascii_uppercase();
    let from_pos = find_keyword_ci(&after_select_upper, "FROM")?;

    let select_list_str = after_select[..from_pos].trim();
    let rest_after_from = after_select[from_pos + "FROM".len()..].trim();
    let rest_upper = rest_after_from.to_ascii_uppercase();

    // Locate WHERE and GROUP BY clauses
    let where_pos = find_keyword_ci(&rest_upper, "WHERE");
    let group_pos = find_keyword_ci(&rest_upper, "GROUP BY");
    let order_pos = find_keyword_ci(&rest_upper, "ORDER BY");

    let from_end = [where_pos, group_pos, order_pos]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(rest_after_from.len());
    let from_clause = rest_after_from[..from_end].trim();
    let source_table = extract_first_table_ident(from_clause);

    let where_expr = where_pos.and_then(|wp| {
        let wstart = wp + "WHERE".len();
        let wend = [group_pos, order_pos]
            .into_iter()
            .flatten()
            .filter(|&p| p > wstart)
            .min()
            .unwrap_or(rest_after_from.len());
        let wclause = rest_after_from[wstart..wend].trim();
        parse_cds_expr_str(&unquote_sql_idents(wclause))
    });

    let mut group_by = Vec::new();
    if let Some(gp) = group_pos {
        let gstart = gp + "GROUP BY".len();
        let gend = order_pos
            .filter(|&p| p > gstart)
            .unwrap_or(rest_after_from.len());
        for part in rest_after_from[gstart..gend].split(',') {
            let col = clean_sql_ident(part);
            if !col.is_empty() {
                group_by.push(col);
            }
        }
    }

    let mut select_all = false;
    let mut columns = Vec::new();
    for item in split_sql_top_level(select_list_str) {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        if item == "*" {
            select_all = true;
            continue;
        }
        let (expr_part, alias_opt) = split_sql_alias(item);
        let unquoted = unquote_sql_idents(expr_part);
        let Some(expr) = parse_cds_expr_str(&unquoted) else {
            continue;
        };
        let is_measure = matches!(expr, CdsExpr::Aggregate { .. });
        let aggregation = match &expr {
            CdsExpr::Aggregate { func, .. } => Some(func.clone()),
            _ => None,
        };
        let alias = alias_opt.unwrap_or_else(|| match &expr {
            CdsExpr::Path(parts) => parts.last().cloned().unwrap_or_else(|| "col".to_owned()),
            CdsExpr::Aggregate { func, .. } => func.clone(),
            _ => "expr".to_owned(),
        });
        columns.push(HdbColumn {
            name: alias,
            source_expr: expr_part.to_owned(),
            expr,
            aggregation,
            is_measure,
        });
    }

    Some(HdbArtifact {
        name: view_name,
        kind: HdbArtifactKind::View,
        source_file: file_name.to_owned(),
        source_tables: if source_table.is_empty() {
            Vec::new()
        } else {
            vec![source_table]
        },
        columns,
        select_all,
        where_expr,
        group_by,
        join: None,
    })
}

fn extract_view_name(header: &str) -> Option<String> {
    let upper = header.to_ascii_uppercase();
    let idx = find_keyword_ci(&upper, "VIEW")?;
    let after = header[idx + "VIEW".len()..].trim();
    let after_upper = after.to_ascii_uppercase();
    let raw = if let Some(as_idx) = find_keyword_ci(&after_upper, "AS") {
        after[..as_idx].trim()
    } else {
        after
    };
    let last_part = raw.rsplit('.').next().unwrap_or(raw);
    let cleaned = clean_sql_ident(last_part);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn extract_first_table_ident(from_clause: &str) -> String {
    let first = from_clause
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_end_matches(',');
    let last_part = first.rsplit('.').next().unwrap_or(first);
    clean_sql_ident(last_part)
}

fn clean_sql_ident(s: &str) -> String {
    s.trim()
        .trim_matches(|c| matches!(c, '"' | '`' | '[' | ']' | ';'))
        .to_owned()
}

/// Convert double-quoted SQL identifiers (`"STOCK"`) into unquoted identifiers (`STOCK`)
/// while preserving single-quoted string literals (`'High'`).
fn unquote_sql_idents(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut in_single = false;
    for ch in src.chars() {
        if ch == '\'' {
            in_single = !in_single;
            out.push(ch);
        } else if ch == '"' && !in_single {
            // Drop double quotes around SQL column/table identifiers
        } else {
            out.push(ch);
        }
    }
    out
}

fn split_sql_top_level(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    for (i, ch) in s.char_indices() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '(' if !in_single && !in_double => depth += 1,
            ')' if !in_single && !in_double => depth = depth.saturating_sub(1),
            ',' if depth == 0 && !in_single && !in_double => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

fn split_sql_alias(item: &str) -> (&str, Option<String>) {
    // Look for top-level ` AS <alias>` from the right
    let upper = item.to_ascii_uppercase();
    let bytes = upper.as_bytes();
    let mut depth = 0usize;
    let mut in_single = false;
    let mut last_as = None;

    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' => in_single = !in_single,
            b'(' if !in_single => depth += 1,
            b')' if !in_single => depth = depth.saturating_sub(1),
            b'A' if !in_single && depth == 0 && upper[i..].starts_with("AS") => {
                let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
                let after_ok = i + 2 >= bytes.len() || !bytes[i + 2].is_ascii_alphanumeric();
                if before_ok && after_ok {
                    last_as = Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }

    if let Some(pos) = last_as {
        let lhs = item[..pos].trim();
        let rhs = clean_sql_ident(&item[pos + 2..]);
        if !rhs.is_empty() {
            return (lhs, Some(rhs));
        }
    }
    (item.trim(), None)
}

fn find_keyword_ci(upper: &str, kw: &str) -> Option<usize> {
    let bytes = upper.as_bytes();
    let mut offset = 0;
    while let Some(rel) = upper[offset..].find(kw) {
        let pos = offset + rel;
        let before_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let end = pos + kw.len();
        let after_ok = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return Some(pos);
        }
        offset = pos + 1;
    }
    None
}

// ---------------------------------------------------------------------------
// `.hdbcalculationview` XML Parser
// ---------------------------------------------------------------------------

pub fn parse_hdbcalculationview(file_name: &str, xml: &str) -> Option<HdbArtifact> {
    let tags = scan_xml_tags(xml);
    if tags.is_empty() {
        return None;
    }

    let mut view_name = file_stem(file_name);
    let mut source_tables: Vec<String> = Vec::new();
    let mut columns: Vec<HdbColumn> = Vec::new();

    // Extract inner text elements like `<resourceUri>...</resourceUri>` and `<formula>...</formula>`
    let resource_uris = extract_xml_element_texts(xml, "resourceUri");
    let filter_texts = extract_xml_element_texts(xml, "filter");
    let ds_uri_map = extract_datasource_uri_map(xml);

    let mut cur_col: Option<PendingCalcCol> = None;
    let mut saw_resource_uri_for_ds = false;

    for uri in &resource_uris {
        let ident = clean_resource_uri(uri);
        if !ident.is_empty() && !source_tables.contains(&ident) {
            source_tables.push(ident);
            saw_resource_uri_for_ds = true;
        }
    }

    // Also inspect formulas scoped to each attribute/measure tag in XML text order
    let formula_map = extract_scoped_formulas(xml);

    // JoinView parsing state
    let mut in_calc_view = false;
    let mut cur_cv_is_join = false;
    let mut cur_cv_join_type = "inner".to_owned();
    let mut cur_cv_inputs: Vec<PendingJoinInput> = Vec::new();
    let mut cur_input_idx: Option<usize> = None;
    let mut cur_cv_join_attrs: Vec<String> = Vec::new();
    let mut cur_cv_view_attrs: Vec<String> = Vec::new();
    let mut join_spec: Option<HdbJoinSpec> = None;

    for tag in &tags {
        let local = xml_local_name(&tag.name);
        if tag.is_closing {
            match local.to_ascii_lowercase().as_str() {
                "attribute" | "measure" | "calculatedattribute" | "calculatedmeasure" => {
                    if let Some(p) = cur_col.take() {
                        push_calc_column(&mut columns, p);
                    }
                }
                "input" => {
                    cur_input_idx = None;
                }
                "calculationview" => {
                    if in_calc_view
                        && join_spec.is_none()
                        && cur_cv_inputs.len() >= 2
                        && (cur_cv_is_join || !cur_cv_join_attrs.is_empty())
                    {
                        join_spec = build_join_spec(
                            &cur_cv_inputs,
                            &cur_cv_join_attrs,
                            &cur_cv_join_type,
                        );
                    }
                    in_calc_view = false;
                    cur_cv_is_join = false;
                    cur_input_idx = None;
                }
                _ => {}
            }
            continue;
        }

        match local.to_ascii_lowercase().as_str() {
            "scenario" | "calculationscenario" => {
                if let Some(id) = tag.attr("id") {
                    let clean = clean_sql_ident(id.rsplit('/').next().unwrap_or(id));
                    if !clean.is_empty() {
                        view_name = clean;
                    }
                }
            }
            "datasource" => {
                if !saw_resource_uri_for_ds
                    && let Some(id) = tag.attr("id")
                {
                    let clean = clean_sql_ident(id.rsplit('.').next().unwrap_or(id));
                    if !clean.is_empty() && !source_tables.contains(&clean) {
                        source_tables.push(clean);
                    }
                }
            }
            "calculationview" => {
                in_calc_view = !tag.is_self_closing;
                cur_cv_is_join = tag
                    .attr("xsi:type")
                    .or_else(|| tag.attr("type"))
                    .is_some_and(|t| t.to_ascii_lowercase().contains("joinview"));
                let jt = tag
                    .attr("joinType")
                    .unwrap_or("inner")
                    .to_ascii_lowercase();
                cur_cv_join_type = if jt.contains("left") {
                    "left".to_owned()
                } else {
                    "inner".to_owned()
                };
                cur_cv_inputs.clear();
                cur_input_idx = None;
                cur_cv_join_attrs.clear();
            }
            "viewattribute" if in_calc_view => {
                if let Some(id) = tag.attr("id") {
                    let clean = clean_sql_ident(id);
                    if !clean.is_empty() && !cur_cv_view_attrs.contains(&clean) {
                        cur_cv_view_attrs.push(clean);
                    }
                }
            }
            "input" if in_calc_view => {
                if let Some(node_raw) = tag.attr("node") {
                    let node_id = node_raw.trim().trim_start_matches('#');
                    let resolved_table = ds_uri_map
                        .get(&node_id.to_ascii_lowercase())
                        .cloned()
                        .unwrap_or_else(|| clean_resource_uri(node_id));
                    if !resolved_table.is_empty() && !source_tables.contains(&resolved_table) {
                        source_tables.push(resolved_table.clone());
                    }
                    cur_cv_inputs.push(PendingJoinInput {
                        table: resolved_table,
                        mappings: Vec::new(),
                    });
                    if !tag.is_self_closing {
                        cur_input_idx = Some(cur_cv_inputs.len() - 1);
                    }
                }
            }
            "mapping" if in_calc_view => {
                if let Some(idx) = cur_input_idx
                    && let (Some(src), Some(tgt)) = (tag.attr("source"), tag.attr("target"))
                {
                    let src_clean = clean_sql_ident(src);
                    let tgt_clean = clean_sql_ident(tgt);
                    if !src_clean.is_empty() && !tgt_clean.is_empty() {
                        cur_cv_inputs[idx].mappings.push((src_clean, tgt_clean));
                    }
                }
            }
            "joinattribute" if in_calc_view => {
                if let Some(jname) = tag.attr("name") {
                    let clean = clean_sql_ident(jname);
                    if !clean.is_empty() {
                        cur_cv_join_attrs.push(clean);
                    }
                }
            }
            "attribute" | "calculatedattribute" => {
                if let Some(id) = tag.attr("id") {
                    let id_str = id.to_owned();
                    let pending = PendingCalcCol {
                        id: id_str.clone(),
                        source_col: tag
                            .attr("columnName")
                            .or_else(|| tag.attr("keyMapping"))
                            .or_else(|| tag.attr("source"))
                            .map(ToOwned::to_owned),
                        aggregation: None,
                        is_measure: false,
                        formula: formula_map.get(&id_str).cloned(),
                    };
                    if tag.is_self_closing {
                        push_calc_column(&mut columns, pending);
                    } else {
                        cur_col = Some(pending);
                    }
                }
            }
            "measure" | "calculatedmeasure" => {
                if let Some(id) = tag.attr("id") {
                    let id_str = id.to_owned();
                    let agg = tag
                        .attr("aggregationType")
                        .map(|a| a.to_ascii_lowercase())
                        .filter(|a| !a.is_empty() && a != "none");
                    let pending = PendingCalcCol {
                        id: id_str.clone(),
                        source_col: tag
                            .attr("columnName")
                            .or_else(|| tag.attr("measureMapping"))
                            .or_else(|| tag.attr("source"))
                            .map(ToOwned::to_owned),
                        aggregation: agg,
                        is_measure: true,
                        formula: formula_map.get(&id_str).cloned(),
                    };
                    if tag.is_self_closing {
                        push_calc_column(&mut columns, pending);
                    } else {
                        cur_col = Some(pending);
                    }
                }
            }
            "keymapping" | "measuremapping" => {
                if let Some(ref mut pending) = cur_col
                    && let Some(cname) = tag.attr("columnName")
                {
                    pending.source_col = Some(cname.to_owned());
                }
            }
            _ => {}
        }
    }

    if let Some(p) = cur_col.take() {
        push_calc_column(&mut columns, p);
    }

    if columns.is_empty() && !cur_cv_view_attrs.is_empty() {
        for va in cur_cv_view_attrs {
            push_calc_column(
                &mut columns,
                PendingCalcCol {
                    id: va.clone(),
                    source_col: Some(va),
                    aggregation: None,
                    is_measure: false,
                    formula: None,
                },
            );
        }
    }

    let where_expr = filter_texts
        .first()
        .and_then(|f| parse_cds_expr_str(&unquote_sql_idents(f)));

    let select_all = columns.is_empty();

    Some(HdbArtifact {
        name: view_name,
        kind: HdbArtifactKind::CalculationView,
        source_file: file_name.to_owned(),
        source_tables,
        columns,
        select_all,
        where_expr,
        group_by: Vec::new(),
        join: join_spec,
    })
}

struct PendingJoinInput {
    table: String,
    mappings: Vec<(String, String)>, // (source_col, target_col)
}

fn build_join_spec(
    inputs: &[PendingJoinInput],
    join_attrs: &[String],
    join_type: &str,
) -> Option<HdbJoinSpec> {
    if inputs.len() < 2 {
        return None;
    }
    let left = &inputs[0];
    let right = &inputs[1];
    let join_target = join_attrs
        .first()
        .cloned()
        .unwrap_or_else(|| "ID".to_owned());

    let left_col = left
        .mappings
        .iter()
        .find(|(_, tgt)| tgt.eq_ignore_ascii_case(&join_target))
        .map(|(src, _)| src.clone())
        .unwrap_or_else(|| join_target.clone());
    let right_col = right
        .mappings
        .iter()
        .find(|(_, tgt)| tgt.eq_ignore_ascii_case(&join_target))
        .map(|(src, _)| src.clone())
        .unwrap_or_else(|| join_target.clone());

    let mut mappings = Vec::new();
    for (src, tgt) in &left.mappings {
        mappings.push(HdbJoinMapping {
            source_table_hint: "left".to_owned(),
            source_col: src.clone(),
            target_col: tgt.clone(),
        });
    }
    for (src, tgt) in &right.mappings {
        mappings.push(HdbJoinMapping {
            source_table_hint: "right".to_owned(),
            source_col: src.clone(),
            target_col: tgt.clone(),
        });
    }

    Some(HdbJoinSpec {
        left_table: left.table.clone(),
        right_table: right.table.clone(),
        left_col,
        right_col,
        join_type: join_type.to_owned(),
        mappings,
    })
}

fn clean_resource_uri(uri: &str) -> String {
    let cleaned = uri
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or(uri.trim())
        .rsplit('.')
        .next()
        .unwrap_or(uri.trim());
    clean_sql_ident(cleaned)
}

fn extract_datasource_uri_map(xml: &str) -> std::collections::BTreeMap<String, String> {
    let mut map = std::collections::BTreeMap::new();
    let lower = xml.to_ascii_lowercase();
    let open_pat = "<datasource";
    let close_pat = "</datasource>";
    let mut offset = 0;

    while let Some(rel) = lower[offset..].find(open_pat) {
        let start = offset + rel;
        let Some(gt_rel) = lower[start..].find('>') else {
            break;
        };
        let header = &xml[start..start + gt_rel + 1];
        let parsed = scan_xml_tags(header);
        let ds_id = parsed.first().and_then(|t| t.attr("id")).map(ToOwned::to_owned);
        if header.ends_with("/>") {
            if let Some(id) = ds_id {
                map.insert(id.to_ascii_lowercase(), clean_resource_uri(&id));
            }
            offset = start + gt_rel + 1;
            continue;
        }
        let body_start = start + gt_rel + 1;
        let Some(end_rel) = lower[body_start..].find(close_pat) else {
            break;
        };
        let body = &xml[body_start..body_start + end_rel];
        if let Some(id) = ds_id {
            let uri = extract_xml_element_texts(body, "resourceUri")
                .into_iter()
                .next()
                .map(|u| clean_resource_uri(&u))
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| clean_resource_uri(&id));
            map.insert(id.to_ascii_lowercase(), uri);
        }
        offset = body_start + end_rel + close_pat.len();
    }
    map
}

// ---------------------------------------------------------------------------
// `.hdbprocedure` SQLScript Parser
// ---------------------------------------------------------------------------

/// Parse all `.hdbprocedure` files in the workspace.
pub fn parse_hdb_procedures(files: &[WorkspaceFile]) -> Vec<HdbProcedure> {
    let mut out = Vec::new();
    for file in files {
        if file.name.to_ascii_lowercase().ends_with(".hdbprocedure")
            && let Some(proc) = parse_hdbprocedure(&file.name, &file.content)
        {
            out.push(proc);
        }
    }
    out
}

pub fn parse_hdbprocedure(file_name: &str, sql: &str) -> Option<HdbProcedure> {
    let cleaned = strip_sql_comments(sql);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }

    let upper = trimmed.to_ascii_uppercase();
    let proc_name = extract_procedure_name(trimmed, &upper).unwrap_or_else(|| file_stem(file_name));

    // Extract body between BEGIN and the last END
    let body = if let Some(begin_pos) = find_keyword_ci(&upper, "BEGIN") {
        let after_begin = &trimmed[begin_pos + "BEGIN".len()..];
        let after_upper = after_begin.to_ascii_uppercase();
        if let Some(end_pos) = find_last_keyword_ci(&after_upper, "END") {
            after_begin[..end_pos].trim().to_owned()
        } else {
            after_begin.trim().to_owned()
        }
    } else {
        trimmed.to_owned()
    };

    let body_upper = body.to_ascii_uppercase();
    let sleep_seconds = extract_sleep_seconds(&body_upper);
    let select_sql = extract_procedure_select(&body, &body_upper);

    Some(HdbProcedure {
        name: proc_name,
        source_file: file_name.to_owned(),
        body,
        sleep_seconds,
        select_sql,
    })
}

fn strip_sql_comments(sql: &str) -> String {
    let bytes = sql.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;

    while i < n {
        let b = bytes[i];
        if !in_single && !in_double && b == b'-' && i + 1 < n && bytes[i + 1] == b'-' {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if !in_single && !in_double && b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(n);
            out.push(' ');
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        }
        let ch = sql[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn extract_procedure_name(sql: &str, upper: &str) -> Option<String> {
    let pos = find_keyword_ci(upper, "PROCEDURE")?;
    let after = sql[pos + "PROCEDURE".len()..].trim_start();
    let end = after
        .find(|c: char| c == '(' || c.is_whitespace())
        .unwrap_or(after.len());
    let raw = &after[..end];
    let last_part = raw.rsplit('.').next().unwrap_or(raw);
    let clean = clean_sql_ident(last_part);
    if clean.is_empty() { None } else { Some(clean) }
}

fn find_last_keyword_ci(upper: &str, kw: &str) -> Option<usize> {
    let bytes = upper.as_bytes();
    let mut offset = 0;
    let mut last = None;
    while let Some(rel) = upper[offset..].find(kw) {
        let pos = offset + rel;
        let before_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let end = pos + kw.len();
        let after_ok = end >= bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            last = Some(pos);
        }
        offset = pos + 1;
    }
    last
}

fn extract_sleep_seconds(body_upper: &str) -> Option<u64> {
    let idx = body_upper.find("SLEEP_SECONDS")?;
    let after = &body_upper[idx + "SLEEP_SECONDS".len()..];
    let open = after.find('(')?;
    let rest = &after[open + 1..];
    let close = rest.find(')')?;
    rest[..close].trim().parse::<u64>().ok()
}

fn extract_procedure_select(body: &str, body_upper: &str) -> Option<String> {
    let pos = find_keyword_ci(body_upper, "SELECT")?;
    let rest = &body[pos..];
    // Take up to the first top-level semicolon
    let mut in_single = false;
    let mut end = rest.len();
    for (i, ch) in rest.char_indices() {
        if ch == '\'' {
            in_single = !in_single;
        } else if ch == ';' && !in_single {
            end = i;
            break;
        }
    }
    let stmt = rest[..end].trim();
    if stmt.is_empty() {
        None
    } else {
        Some(stmt.to_owned())
    }
}

#[derive(Clone)]
struct PendingCalcCol {
    id: String,
    source_col: Option<String>,
    aggregation: Option<String>,
    is_measure: bool,
    formula: Option<String>,
}

fn push_calc_column(columns: &mut Vec<HdbColumn>, p: PendingCalcCol) {
    let PendingCalcCol {
        id,
        source_col,
        aggregation,
        is_measure,
        formula,
    } = p;
    if columns.iter().any(|c| c.name.eq_ignore_ascii_case(&id)) {
        return;
    }

    let (source_expr, expr) = if let Some(form) = formula {
        let cleaned = unquote_sql_idents(&form);
        let parsed =
            parse_cds_expr_str(&cleaned).unwrap_or_else(|| CdsExpr::Path(vec![id.clone()]));
        let final_expr = if let Some(agg) = &aggregation {
            if matches!(parsed, CdsExpr::Aggregate { .. }) {
                parsed
            } else {
                CdsExpr::Aggregate {
                    func: agg.clone(),
                    arg: Some(Box::new(parsed)),
                }
            }
        } else {
            parsed
        };
        (form, final_expr)
    } else {
        let col_ref = source_col.unwrap_or_else(|| id.clone());
        let base_expr = CdsExpr::Path(vec![col_ref.clone()]);
        if let Some(agg) = &aggregation {
            let arg = if agg == "count" && col_ref.eq_ignore_ascii_case(&id) {
                None
            } else {
                Some(Box::new(base_expr))
            };
            (
                format!("{agg}({col_ref})"),
                CdsExpr::Aggregate {
                    func: agg.clone(),
                    arg,
                },
            )
        } else {
            (col_ref, base_expr)
        }
    };

    columns.push(HdbColumn {
        name: id,
        source_expr,
        expr,
        aggregation,
        is_measure,
    });
}

fn extract_xml_element_texts(xml: &str, tag_local: &str) -> Vec<String> {
    let mut results = Vec::new();
    let lower = xml.to_ascii_lowercase();
    let open_pat = format!("<{}", tag_local.to_ascii_lowercase());
    let close_pat = format!("</{}>", tag_local.to_ascii_lowercase());
    let mut offset = 0;

    while let Some(rel) = lower[offset..].find(&open_pat) {
        let start = offset + rel;
        let Some(gt_rel) = lower[start..].find('>') else {
            break;
        };
        let content_start = start + gt_rel + 1;
        if xml[start..content_start].ends_with("/>") {
            offset = content_start;
            continue;
        }
        let Some(end_rel) = lower[content_start..].find(&close_pat) else {
            break;
        };
        let text = xml[content_start..content_start + end_rel].trim();
        if !text.is_empty() {
            results.push(
                text.replace("&amp;", "&")
                    .replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&quot;", "\"")
                    .replace("&apos;", "'"),
            );
        }
        offset = content_start + end_rel + close_pat.len();
    }
    results
}

fn extract_scoped_formulas(xml: &str) -> std::collections::BTreeMap<String, String> {
    let mut map = std::collections::BTreeMap::new();
    let lower = xml.to_ascii_lowercase();
    for tag in [
        "measure",
        "calculatedmeasure",
        "attribute",
        "calculatedattribute",
    ] {
        let open_pat = format!("<{tag}");
        let close_pat = format!("</{tag}>");
        let mut offset = 0;
        while let Some(rel) = lower[offset..].find(&open_pat) {
            let start = offset + rel;
            let Some(gt_rel) = lower[start..].find('>') else {
                break;
            };
            let header = &xml[start..start + gt_rel + 1];
            if header.ends_with("/>") {
                offset = start + gt_rel + 1;
                continue;
            }
            let body_start = start + gt_rel + 1;
            let Some(end_rel) = lower[body_start..].find(&close_pat) else {
                break;
            };
            let body = &xml[body_start..body_start + end_rel];
            if let Some(formula) = extract_xml_element_texts(body, "formula")
                .into_iter()
                .next()
            {
                let parsed_tags = scan_xml_tags(header);
                if let Some(id) = parsed_tags.first().and_then(|t| t.attr("id")) {
                    map.insert(id.to_owned(), formula);
                }
            }
            offset = body_start + end_rel + close_pat.len();
        }
    }
    map
}

fn file_stem(path: &str) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    base.split('.').next().unwrap_or(base).to_owned()
}
