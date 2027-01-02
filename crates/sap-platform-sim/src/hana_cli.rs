//! `hana-cli` emulator for **SAP HANA Cloud** inspecting the pre-seeded `/DMO/*`,
//! Bookshop, and `SAP_DOCS_VECTORS` schemas (pure Rust, zero OS/network deps, WASM-ready).

use crate::topology::PlatformTopology;
use sap_playground_core::{
    SeedTable, WorkspaceFile, bookshop_seed_tables, dmo_seed_tables, hana_vector_seed_table,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn strip_comment_args(raw_args: &[String]) -> Vec<String> {
    let mut cleaned = Vec::with_capacity(raw_args.len());
    for arg in raw_args {
        if arg.starts_with('#') {
            break;
        }
        cleaned.push(arg.clone());
    }
    cleaned
}

fn strip_sql_inline_comment(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut in_single = false;
    let mut in_double = false;
    let chars: Vec<char> = sql.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\'' && !in_double {
            in_single = !in_single;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == '#' && !in_single && !in_double && (i == 0 || chars[i - 1].is_whitespace()) {
            break;
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn seeded_views() -> Vec<(String, String, String, String)> {
    vec![
        (
            "DMO_FLIGHT".to_owned(),
            "ZI_FLIGHT_ANALYTICS".to_owned(),
            "CALCULATION VIEW".to_owned(),
            "/DMO/FLIGHT".to_owned(),
        ),
        (
            "DMO_FLIGHT".to_owned(),
            "ZI_TRAVEL_SUMMARY".to_owned(),
            "SQL VIEW".to_owned(),
            "/DMO/TRAVEL".to_owned(),
        ),
        (
            "SIM_BOOKSHOP_HANA".to_owned(),
            "CATALOGSERVICE_BOOKS".to_owned(),
            "CDS VIEW ENTITY".to_owned(),
            "Books".to_owned(),
        ),
        (
            "SIM_VECTOR_ENGINE".to_owned(),
            "V_SEMANTIC_DOCS".to_owned(),
            "VECTOR VIEW".to_owned(),
            "SAP_DOCS_VECTORS".to_owned(),
        ),
        (
            "SIM_MYHANAAPP".to_owned(),
            "V_INTERACTION".to_owned(),
            "CALCULATION VIEW".to_owned(),
            "APP_INTERACTIONS_HEADERS".to_owned(),
        ),
    ]
}

#[derive(Debug, Clone)]
struct ViewColumnMeta {
    name: String,
    is_key: bool,
    cds_type: String,
    hana_type: String,
}

#[derive(Debug, Clone)]
struct InspectedViewMeta {
    schema: String,
    name: String,
    view_type: String,
    is_calc_view: bool,
    base_table: String,
    columns: Vec<ViewColumnMeta>,
}

fn infer_view_column_types(col_name: &str, idx: usize, xml_attrs: &str) -> ViewColumnMeta {
    let upper = col_name.to_ascii_uppercase();
    let explicit_key = xml_attrs.contains("key=\"true\"") || xml_attrs.contains("isKey=\"true\"");
    let is_key = explicit_key || idx == 0 || upper == "PARTNER" || upper == "ID";

    if let Some(dt) = extract_xml_attr(xml_attrs, "datatype") {
        let dt_upper = dt.to_ascii_uppercase();
        let len = extract_xml_attr(xml_attrs, "length").and_then(|v| v.parse::<u32>().ok());
        let scale = extract_xml_attr(xml_attrs, "scale").and_then(|v| v.parse::<u32>().ok());
        let (cds_type, hana_type) = match dt_upper.as_str() {
            "NVARCHAR" | "VARCHAR" | "ALPHANUM" | "SHORTTEXT" => {
                let l = len.unwrap_or(255);
                (format!("String({l})"), format!("NVARCHAR({l})"))
            }
            "DECIMAL" | "DEC" => {
                let p = len.unwrap_or(10);
                let s = scale.unwrap_or(2);
                (format!("Decimal({p}, {s})"), format!("DECIMAL({p}, {s})"))
            }
            "INTEGER" | "INT" | "BIGINT" | "SMALLINT" => {
                ("Integer".to_owned(), dt_upper.clone())
            }
            "TIMESTAMP" | "SECONDDATE" => ("Timestamp".to_owned(), "TIMESTAMP".to_owned()),
            "DATE" => ("Date".to_owned(), "DATE".to_owned()),
            "BOOLEAN" => ("Boolean".to_owned(), "BOOLEAN".to_owned()),
            "DOUBLE" | "REAL" => ("Double".to_owned(), dt_upper.clone()),
            _ => ("String(255)".to_owned(), "NVARCHAR(255)".to_owned()),
        };
        return ViewColumnMeta {
            name: col_name.to_owned(),
            is_key,
            cds_type,
            hana_type,
        };
    }

    let (cds_type, hana_type) = if upper == "PARTNER" || upper == "PARTNER_ID" {
        ("String(10)", "NVARCHAR(10)")
    } else if upper == "COUNTRY_CODE"
        || upper == "CURRENCY_CODE"
        || upper == "COUNTRY"
        || upper == "CURRENCY"
        || upper == "LANGU"
        || upper == "LANGUAGE"
    {
        ("String(3)", "NVARCHAR(3)")
    } else if upper == "TEXT"
        || upper == "LOGTEXT"
        || upper == "DESCRIPTION"
        || upper.ends_with("_TEXT")
    {
        ("String(1024)", "NVARCHAR(1024)")
    } else if upper == "DATE"
        || upper == "TIMESTAMP"
        || upper == "CREATEDAT"
        || upper == "MODIFIEDAT"
        || upper.ends_with("_DATE")
    {
        ("Timestamp", "TIMESTAMP")
    } else if upper == "PRICE"
        || upper == "AMOUNT"
        || upper == "TOTAL_PRICE"
        || upper == "FEE"
        || upper.ends_with("_PRICE")
        || upper.ends_with("_AMOUNT")
    {
        ("Decimal(10, 2)", "DECIMAL(10, 2)")
    } else if upper == "ID"
        || upper == "COUNT"
        || upper == "QUANTITY"
        || upper == "STOCK"
        || upper.ends_with("_ID")
    {
        ("Integer", "INTEGER")
    } else {
        ("String(255)", "NVARCHAR(255)")
    };

    ViewColumnMeta {
        name: col_name.to_owned(),
        is_key,
        cds_type: cds_type.to_owned(),
        hana_type: hana_type.to_owned(),
    }
}

fn extract_xml_attr<'a>(tag_body: &'a str, attr_name: &str) -> Option<&'a str> {
    let double_pat = format!("{attr_name}=\"");
    if let Some(pos) = tag_body.find(&double_pat) {
        let rest = &tag_body[pos + double_pat.len()..];
        if let Some(end) = rest.find('"') {
            return Some(&rest[..end]);
        }
    }
    let single_pat = format!("{attr_name}='");
    if let Some(pos) = tag_body.find(&single_pat) {
        let rest = &tag_body[pos + single_pat.len()..];
        if let Some(end) = rest.find('\'') {
            return Some(&rest[..end]);
        }
    }
    None
}

fn parse_calcview_xml_columns(xml: &str) -> Vec<ViewColumnMeta> {
    // Prefer attributes/measures inside <logicalModel> when present so intermediate
    // calculation node columns don't pollute the final output projection.
    let scope = if let Some(start) = xml.find("<logicalModel") {
        if let Some(end_rel) = xml[start..].find("</logicalModel>") {
            &xml[start..start + end_rel]
        } else {
            &xml[start..]
        }
    } else {
        xml
    };

    let mut cols = extract_xml_view_tags(scope);
    if cols.is_empty() && scope.len() != xml.len() {
        cols = extract_xml_view_tags(xml);
    }
    cols
}

fn extract_xml_view_tags(xml: &str) -> Vec<ViewColumnMeta> {
    let mut cols: Vec<ViewColumnMeta> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut cursor = 0usize;

    while let Some(rel_lt) = xml[cursor..].find('<') {
        let lt = cursor + rel_lt;
        let Some(rel_gt) = xml[lt..].find('>') else {
            break;
        };
        let gt = lt + rel_gt;
        let tag_inner = xml[lt + 1..gt].trim();
        cursor = gt + 1;

        let tag_name = tag_inner
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        if matches!(tag_name, "attribute" | "viewAttribute" | "measure")
            && let Some(id) = extract_xml_attr(tag_inner, "id")
            && !id.is_empty()
            && !seen.iter().any(|s| s.eq_ignore_ascii_case(id))
        {
            seen.push(id.to_owned());
            let idx = cols.len();
            cols.push(infer_view_column_types(id, idx, tag_inner));
        }
    }

    cols
}

fn parse_hdbview_columns(sql: &str) -> Vec<ViewColumnMeta> {
    let upper = sql.to_ascii_uppercase();
    let Some(sel_pos) = upper.find("SELECT ") else {
        return Vec::new();
    };
    let rest = &sql[sel_pos + 7..];
    let rest_upper = rest.to_ascii_uppercase();
    let from_pos = rest_upper.find(" FROM ").unwrap_or(rest.len());
    let select_list = rest[..from_pos].trim();
    if select_list == "*" || select_list.is_empty() {
        return Vec::new();
    }
    let mut cols = Vec::new();
    for (idx, part) in select_list.split(',').enumerate() {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let col_name = if let Some((_, alias)) = p.rsplit_once(" AS ").or_else(|| p.rsplit_once(" as ")) {
            alias.trim().trim_matches('"').trim_matches('\'')
        } else {
            p.rsplit('.').next().unwrap_or(p).trim().trim_matches('"')
        };
        if !col_name.is_empty() && col_name != "*" {
            cols.push(infer_view_column_types(col_name, idx, ""));
        }
    }
    cols
}

fn file_stem_upper(path: &str) -> String {
    let base = path.replace('\\', "/");
    let fname = base.rsplit('/').next().unwrap_or(&base);
    fname
        .split('.')
        .next()
        .unwrap_or(fname)
        .to_ascii_uppercase()
}

fn resolve_workspace_schema(topology: &PlatformTopology) -> String {
    topology
        .active_space()
        .and_then(|sp| {
            sp.service_instances
                .iter()
                .find(|s| s.service == "hana" || s.service == "hana-cloud")
                .map(|s| format!("SIM_{}", s.name.to_ascii_uppercase().replace('-', "_")))
        })
        .unwrap_or_else(|| "SIM_WORKSPACE".to_owned())
}

fn all_views_with_workspace(
    files: &[WorkspaceFile],
    topology: &PlatformTopology,
) -> Vec<(String, String, String, String)> {
    let ws_schema = resolve_workspace_schema(topology);
    let mut views = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    for f in files {
        let lower = f.name.to_ascii_lowercase();
        if lower.ends_with(".hdbcalculationview") {
            let name = extract_xml_attr(&f.content, "id")
                .filter(|id| !id.is_empty() && !id.contains(' '))
                .map(str::to_owned)
                .unwrap_or_else(|| file_stem_upper(&f.name));
            if !seen.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
                seen.push(name.clone());
                views.push((
                    ws_schema.clone(),
                    name,
                    "CALCULATION VIEW".to_owned(),
                    f.name.clone(),
                ));
            }
        } else if lower.ends_with(".hdbview") {
            let name = file_stem_upper(&f.name);
            if !seen.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
                seen.push(name.clone());
                views.push((
                    ws_schema.clone(),
                    name,
                    "SQL VIEW".to_owned(),
                    f.name.clone(),
                ));
            }
        }
    }

    for (schema, name, kind, base) in seeded_views() {
        if !seen.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
            seen.push(name.clone());
            views.push((schema, name, kind, base));
        }
    }

    views
}

fn resolve_inspected_view(
    view_name: &str,
    files: &[WorkspaceFile],
    topology: &PlatformTopology,
) -> Option<InspectedViewMeta> {
    let ws_schema = resolve_workspace_schema(topology);
    let target = view_name.trim().trim_matches('"');

    // 1. Check workspace .hdbcalculationview / .hdbview files FIRST
    for f in files {
        let lower = f.name.to_ascii_lowercase();
        if lower.ends_with(".hdbcalculationview") {
            let stem = file_stem_upper(&f.name);
            let xml_id = extract_xml_attr(&f.content, "id").unwrap_or("");
            if stem.eq_ignore_ascii_case(target) || xml_id.eq_ignore_ascii_case(target) {
                let mut cols = parse_calcview_xml_columns(&f.content);
                let resolved_name = if !stem.is_empty() && stem.eq_ignore_ascii_case(target) {
                    stem
                } else if !xml_id.is_empty() {
                    xml_id.to_owned()
                } else {
                    target.to_ascii_uppercase()
                };
                if cols.is_empty() && resolved_name.eq_ignore_ascii_case("V_INTERACTION") {
                    cols = default_v_interaction_columns();
                }
                return Some(InspectedViewMeta {
                    schema: ws_schema,
                    name: resolved_name,
                    view_type: "CALCULATION VIEW".to_owned(),
                    is_calc_view: true,
                    base_table: f.name.clone(),
                    columns: cols,
                });
            }
        } else if lower.ends_with(".hdbview") {
            let stem = file_stem_upper(&f.name);
            if stem.eq_ignore_ascii_case(target) {
                let cols = parse_hdbview_columns(&f.content);
                return Some(InspectedViewMeta {
                    schema: ws_schema,
                    name: stem,
                    view_type: "SQL VIEW".to_owned(),
                    is_calc_view: false,
                    base_table: f.name.clone(),
                    columns: cols,
                });
            }
        }
    }

    // 2. Built-in V_INTERACTION calculation view metadata fallback
    if target.eq_ignore_ascii_case("V_INTERACTION") {
        return Some(InspectedViewMeta {
            schema: "SIM_MYHANAAPP".to_owned(),
            name: "V_INTERACTION".to_owned(),
            view_type: "CALCULATION VIEW".to_owned(),
            is_calc_view: true,
            base_table: "APP_INTERACTIONS_HEADERS".to_owned(),
            columns: default_v_interaction_columns(),
        });
    }

    // 3. Other seeded views fallback
    for (schema, name, kind, base) in seeded_views() {
        if name.eq_ignore_ascii_case(target) {
            let tables = all_seed_tables();
            let cols = tables
                .iter()
                .find(|(_, t)| t.name.eq_ignore_ascii_case(&base))
                .map(|(_, t)| {
                    t.columns
                        .iter()
                        .enumerate()
                        .map(|(idx, col)| infer_view_column_types(col, idx, ""))
                        .collect()
                })
                .unwrap_or_default();
            return Some(InspectedViewMeta {
                schema,
                name,
                is_calc_view: kind.contains("CALCULATION"),
                view_type: kind,
                base_table: base,
                columns: cols,
            });
        }
    }

    None
}

fn default_v_interaction_columns() -> Vec<ViewColumnMeta> {
    vec![
        ViewColumnMeta {
            name: "PARTNER".to_owned(),
            is_key: true,
            cds_type: "String(10)".to_owned(),
            hana_type: "NVARCHAR(10)".to_owned(),
        },
        ViewColumnMeta {
            name: "COUNTRY_CODE".to_owned(),
            is_key: false,
            cds_type: "String(3)".to_owned(),
            hana_type: "NVARCHAR(3)".to_owned(),
        },
        ViewColumnMeta {
            name: "TEXT".to_owned(),
            is_key: false,
            cds_type: "String(1024)".to_owned(),
            hana_type: "NVARCHAR(1024)".to_owned(),
        },
        ViewColumnMeta {
            name: "DATE".to_owned(),
            is_key: false,
            cds_type: "Timestamp".to_owned(),
            hana_type: "TIMESTAMP".to_owned(),
        },
        ViewColumnMeta {
            name: "PRICE".to_owned(),
            is_key: false,
            cds_type: "Decimal(10, 2)".to_owned(),
            hana_type: "DECIMAL(10, 2)".to_owned(),
        },
        ViewColumnMeta {
            name: "CURRENCY_CODE".to_owned(),
            is_key: false,
            cds_type: "String(3)".to_owned(),
            hana_type: "NVARCHAR(3)".to_owned(),
        },
    ]
}

fn format_view_as_cds(view: &InspectedViewMeta) -> Vec<String> {
    let mut lines = vec!["@cds.persistence.exists".to_owned()];
    if view.is_calc_view {
        lines.push("@cds.persistence.calcview".to_owned());
    }
    lines.push(format!("entity {} {{", view.name));
    let pad = view
        .columns
        .iter()
        .map(|c| if c.is_key { 4 + c.name.len() } else { c.name.len() })
        .max()
        .unwrap_or(16)
        .max(16);
    for col in &view.columns {
        let lhs = if col.is_key {
            format!("key {}", col.name)
        } else {
            col.name.clone()
        };
        lines.push(format!("  {lhs:<pad$} : {};", col.cds_type));
    }
    lines.push("}".to_owned());
    lines
}

fn format_view_as_sql(view: &InspectedViewMeta) -> Vec<String> {
    let mut lines = vec![format!("CREATE VIEW \"{}\".\"{}\" (", view.schema, view.name)];
    for (idx, col) in view.columns.iter().enumerate() {
        let comma = if idx + 1 < view.columns.len() { "," } else { "" };
        lines.push(format!("  \"{}\" {}{comma}", col.name, col.hana_type));
    }
    lines.push(format!(") AS SELECT * FROM \"{}\";", view.base_table));
    lines
}

fn all_procedures_with_workspace(
    files: &[WorkspaceFile],
    topology: &PlatformTopology,
) -> Vec<(String, String, String, String)> {
    let ws_schema = resolve_workspace_schema(topology);
    let mut procs = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    for f in files {
        if f.name.to_ascii_lowercase().ends_with(".hdbprocedure") {
            let proc_name = extract_hdbprocedure_name(&f.content)
                .unwrap_or_else(|| file_stem_upper(&f.name));
            if !seen.iter().any(|s| s.eq_ignore_ascii_case(&proc_name)) {
                seen.push(proc_name.clone());
                procs.push((
                    ws_schema.clone(),
                    proc_name,
                    "SQLSCRIPT".to_owned(),
                    "READ/WRITE".to_owned(),
                ));
            }
        }
    }

    for (schema, name, lang, mode) in [
        ("DMO_FLIGHT", "DMO_GET_FLIGHT_STATS", "SQLSCRIPT", "READ ONLY"),
        (
            "SIM_VECTOR_ENGINE",
            "SIM_REFRESH_EMBEDDINGS",
            "SQLSCRIPT",
            "READ/WRITE",
        ),
    ] {
        if !seen.iter().any(|s| s.eq_ignore_ascii_case(name)) {
            seen.push(name.to_owned());
            procs.push((
                schema.to_owned(),
                name.to_owned(),
                lang.to_owned(),
                mode.to_owned(),
            ));
        }
    }

    procs
}

fn extract_hdbprocedure_name(content: &str) -> Option<String> {
    let upper = content.to_ascii_uppercase();
    let pos = upper.find("PROCEDURE ")?;
    let rest = content[pos + "PROCEDURE ".len()..].trim_start();
    let end = rest
        .find(|c: char| c.is_whitespace() || c == '(')
        .unwrap_or(rest.len());
    let raw = rest[..end].trim().trim_matches('"');
    let name = raw.rsplit('.').next().unwrap_or(raw).trim_matches('"');
    if name.is_empty() {
        None
    } else {
        Some(name.to_owned())
    }
}

fn all_seed_tables() -> Vec<(String, SeedTable)> {
    let mut tables = Vec::new();
    for t in dmo_seed_tables() {
        tables.push(("DMO_FLIGHT".to_owned(), t));
    }
    for t in bookshop_seed_tables() {
        tables.push(("SIM_BOOKSHOP_HANA".to_owned(), t));
    }
    tables.push(("SIM_VECTOR_ENGINE".to_owned(), hana_vector_seed_table()));
    tables
}

fn all_tables_with_workspace(
    files: &[WorkspaceFile],
    topology: &PlatformTopology,
) -> Vec<(String, SeedTable)> {
    let ws_schema = resolve_workspace_schema(topology);
    let mut tables = all_seed_tables();

    // 1. Discover tables from workspace .cds files (skipping service projections & @cds.persistence.exists views)
    for f in files {
        if !f.name.to_ascii_lowercase().ends_with(".cds") {
            continue;
        }
        for (tbl_name, cols) in parse_cds_table_entities(&f.content) {
            if !tables
                .iter()
                .any(|(_, t)| t.name.eq_ignore_ascii_case(&tbl_name))
            {
                tables.push((
                    ws_schema.clone(),
                    SeedTable {
                        name: tbl_name,
                        columns: cols,
                        rows: Vec::new(),
                    },
                ));
            }
        }
    }

    // 2. Discover & populate tables from workspace .csv files
    for f in files {
        if !f.name.to_ascii_lowercase().ends_with(".csv") {
            continue;
        }
        let Some(csv_table) = parse_csv_workspace_table(&f.name, &f.content) else {
            continue;
        };
        if let Some((_, existing)) = tables
            .iter_mut()
            .find(|(_, t)| t.name.eq_ignore_ascii_case(&csv_table.name))
        {
            if existing.columns.is_empty() {
                existing.columns = csv_table.columns;
            } else {
                for c in &csv_table.columns {
                    if !existing
                        .columns
                        .iter()
                        .any(|ec| ec.eq_ignore_ascii_case(c))
                    {
                        existing.columns.push(c.clone());
                    }
                }
            }
            existing.rows = csv_table.rows;
        } else {
            tables.push((ws_schema.clone(), csv_table));
        }
    }

    tables
}

fn parse_cds_table_entities(content: &str) -> Vec<(String, Vec<String>)> {
    let mut result = Vec::new();
    let mut namespace = String::new();
    let mut in_service = false;
    let mut prev_was_persistence_exists = false;
    let mut current_entity: Option<(String, Vec<String>)> = None;
    let mut brace_depth = 0i32;

    for raw_line in content.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.contains("@cds.persistence.exists") || line.contains("@cds.persistence.calcview") {
            prev_was_persistence_exists = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("namespace ") {
            namespace = rest.trim_end_matches(';').trim().to_owned();
            continue;
        }
        if line.starts_with("service ") {
            in_service = true;
        }

        if let Some((ref name, ref mut cols)) = current_entity {
            let opens = line.matches('{').count() as i32;
            let closes = line.matches('}').count() as i32;
            if brace_depth == 1
                && !line.starts_with('}')
                && !line.starts_with('@')
                && let Some((lhs, rhs)) = line.split_once(':')
            {
                let field_raw = lhs
                    .trim()
                    .strip_prefix("key ")
                    .unwrap_or(lhs.trim())
                    .trim();
                if !field_raw.is_empty()
                    && field_raw
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    let rhs_lower = rhs.trim().to_ascii_lowercase();
                    let col = if rhs_lower.starts_with("country")
                        || rhs_lower.starts_with("currency")
                    {
                        format!("{}_CODE", field_raw.to_ascii_uppercase())
                    } else if rhs_lower.starts_with("association to ")
                        && !rhs_lower.contains("many")
                    {
                        format!("{}_ID", field_raw.to_ascii_uppercase())
                    } else if rhs_lower.contains("many ") {
                        String::new()
                    } else {
                        field_raw.to_ascii_uppercase()
                    };
                    if !col.is_empty() && !cols.contains(&col) {
                        cols.push(col);
                    }
                }
            }
            brace_depth += opens - closes;
            if brace_depth <= 0 {
                result.push((name.clone(), cols.clone()));
                current_entity = None;
                brace_depth = 0;
            }
            continue;
        }

        if !in_service
            && let Some(rest) = line.strip_prefix("entity ")
            && !rest.contains(" as projection on ")
            && !rest.contains(" as select from ")
        {
            if prev_was_persistence_exists {
                prev_was_persistence_exists = false;
                continue;
            }
            let ent_name = rest
                .split(|c: char| c.is_whitespace() || c == '{' || c == ':')
                .next()
                .unwrap_or("")
                .trim();
            if !ent_name.is_empty() {
                let full_name = if namespace.is_empty() {
                    ent_name.replace('.', "_").to_ascii_uppercase()
                } else {
                    format!("{}_{}", namespace.replace('.', "_"), ent_name.replace('.', "_"))
                        .to_ascii_uppercase()
                };
                let mut cols = Vec::new();
                if rest.contains(": cuid") || rest.contains(", cuid") {
                    cols.push("ID".to_owned());
                }
                let opens = line.matches('{').count() as i32;
                let closes = line.matches('}').count() as i32;
                if opens > closes {
                    current_entity = Some((full_name, cols));
                    brace_depth = opens - closes;
                } else {
                    result.push((full_name, cols));
                }
            }
            continue;
        }

        if !line.starts_with('@') {
            prev_was_persistence_exists = false;
        }
    }

    result
}

fn parse_csv_workspace_table(file_name: &str, content: &str) -> Option<SeedTable> {
    let mut non_empty = content.lines().map(str::trim).filter(|l| !l.is_empty());
    let header_line = non_empty.next()?;
    let delim = if header_line.contains(';')
        && header_line.matches(';').count() >= header_line.matches(',').count()
    {
        ';'
    } else {
        ','
    };

    let columns: Vec<String> = split_csv_line(header_line, delim)
        .into_iter()
        .map(|c| c.trim().trim_matches('"').to_owned())
        .filter(|c| !c.is_empty())
        .collect();
    if columns.is_empty() {
        return None;
    }

    let base = file_name.replace('\\', "/");
    let fname = base.rsplit('/').next().unwrap_or(&base);
    let stem = fname
        .strip_suffix(".csv")
        .or_else(|| fname.strip_suffix(".CSV"))
        .unwrap_or(fname);
    let table_name = stem.replace(['-', '.'], "_").to_ascii_uppercase();

    let mut rows = Vec::new();
    for line in non_empty {
        let cells = split_csv_line(line, delim);
        let mut row = BTreeMap::new();
        for (idx, col) in columns.iter().enumerate() {
            let raw = cells.get(idx).map(String::as_str).unwrap_or("").trim();
            let val = parse_csv_cell_value(raw);
            row.insert(col.clone(), val);
        }
        rows.push(row);
    }

    Some(SeedTable {
        name: table_name,
        columns,
        rows,
    })
}

fn split_csv_line(line: &str, delim: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '"' {
            if in_quotes && chars.get(i + 1) == Some(&'"') {
                cur.push('"');
                i += 2;
                continue;
            }
            in_quotes = !in_quotes;
            i += 1;
            continue;
        }
        if ch == delim && !in_quotes {
            out.push(std::mem::take(&mut cur));
            i += 1;
            continue;
        }
        cur.push(ch);
        i += 1;
    }
    out.push(cur);
    out
}

fn parse_csv_cell_value(raw: &str) -> Value {
    if raw.is_empty() || raw.eq_ignore_ascii_case("NULL") {
        return Value::Null;
    }
    if raw.eq_ignore_ascii_case("true") {
        return Value::Bool(true);
    }
    if raw.eq_ignore_ascii_case("false") {
        return Value::Bool(false);
    }
    // Preserve leading-zero codes (like "0001") as strings
    let has_leading_zero = raw.len() > 1 && raw.starts_with('0') && !raw.starts_with("0.");
    if !has_leading_zero {
        if let Ok(i) = raw.parse::<i64>() {
            return json!(i);
        }
        if let Ok(f) = raw.parse::<f64>() {
            return json!(f);
        }
    }
    Value::String(raw.to_owned())
}

fn infer_hana_type(table: &SeedTable, col: &str) -> &'static str {
    if col.eq_ignore_ascii_case("EMBEDDING") {
        return "REAL_VECTOR(8)";
    }
    for row in &table.rows {
        if let Some(val) = row.get(col) {
            return match val {
                Value::Null => continue,
                Value::Bool(_) => "BOOLEAN",
                Value::Number(n) if n.is_i64() || n.is_u64() => "INTEGER",
                Value::Number(_) => "DECIMAL(15,2)",
                Value::String(_) => "NVARCHAR(255)",
                Value::Array(_) => "REAL_VECTOR(8)",
                Value::Object(_) => "NCLOB",
            };
        }
    }
    "NVARCHAR(255)"
}

/// Executes a `hana-cli` command against the pre-seeded **SAP HANA Cloud** sandbox schemas.
/// Returns `(exit_code, output_lines, is_json)`.
pub fn exec_hana_cli(args: &[String], topology: &PlatformTopology) -> (i32, Vec<String>, bool) {
    exec_hana_cli_with_files(args, &[], topology)
}

/// Executes a `hana-cli` command with access to virtual workspace `files` (for `import`/`connectViaServiceKey`).
pub fn exec_hana_cli_with_files(
    raw_args: &[String],
    files: &[WorkspaceFile],
    topology: &PlatformTopology,
) -> (i32, Vec<String>, bool) {
    let args = strip_comment_args(raw_args);
    let want_json = args
        .iter()
        .any(|a| a == "--json" || a == "--format=json" || a == "--output=json" || a == "-o=json")
        || args.windows(2).any(|w| {
            (w[0] == "--format" || w[0] == "-f" || w[0] == "-o" || w[0] == "--output")
                && w[1].eq_ignore_ascii_case("json")
        });

    if args.is_empty() || args[0] == "--help" || args[0] == "-h" || args[0] == "help" {
        return (
            0,
            vec![
                "SAP HANA Cloud Developer CLI (`hana-cli`) — SAP Business AI Platform Sandbox"
                    .to_owned(),
                "Supported commands:".to_owned(),
                "  hana-cli version".to_owned(),
                "  hana-cli status".to_owned(),
                "  hana-cli connect [--user <user>] [--host <host>]".to_owned(),
                "  hana-cli connectViaServiceKey [<instance>] [<key>]".to_owned(),
                "  hana-cli schemas [--format json]".to_owned(),
                "  hana-cli tables [--format json]".to_owned(),
                "  hana-cli views [--schema <schema>] [--format json]".to_owned(),
                "  hana-cli procedures [--schema <schema>] [--format json]".to_owned(),
                "  hana-cli inspectTable <name> [--format json]".to_owned(),
                "  hana-cli inspectView -v <view> [-o cds|sql|json]".to_owned(),
                "  hana-cli querySimple \"<SELECT ...>\" [--format json]".to_owned(),
                "  hana-cli healthCheck [--format json]".to_owned(),
                "  hana-cli import [--table <name>] [--file <path>]".to_owned(),
                "  hana-cli export [<table-name>] [--format json]".to_owned(),
            ],
            false,
        );
    }

    match args[0].as_str() {
        "version" | "-v" | "--version" => {
            if want_json {
                let doc = json!({
                    "cli": "hana-cli",
                    "version": "2027.1.0-sandbox",
                    "database": "SAP HANA Cloud (QRC 4/2026 simulated)",
                    "vectorEngine": true
                });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            (
                0,
                vec![
                    "hana-cli v2027.1.0-sandbox (SAP HANA Cloud on SAP Business AI Platform)"
                        .to_owned(),
                    "SAP HANA Cloud Vector Engine: enabled (REAL_VECTOR, COSINE_SIMILARITY)"
                        .to_owned(),
                ],
                false,
            )
        }
        "status" => {
            let region = topology
                .active_subaccount()
                .map(|s| s.region.as_str())
                .unwrap_or("eu10");
            let hana_instances: Vec<&str> = topology
                .active_space()
                .map(|sp| {
                    sp.service_instances
                        .iter()
                        .filter(|s| s.service == "hana" || s.service == "hana-cloud")
                        .map(|s| s.name.as_str())
                        .collect()
                })
                .unwrap_or_default();
            let tables = all_seed_tables();
            if want_json {
                let doc = json!({
                    "status": "CONNECTED",
                    "host": format!("simulated-sandbox-hana.{region}.hanacloud.ondemand.com:443"),
                    "user": topology.target.user,
                    "hdiContainers": hana_instances,
                    "tableCount": tables.len(),
                    "vectorEngine": "ENABLED"
                });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            (
                0,
                vec![
                    "SAP HANA Cloud Status: CONNECTED".to_owned(),
                    format!(
                        "  Host:           simulated-sandbox-hana.{region}.hanacloud.ondemand.com:443"
                    ),
                    format!("  User:           {}", topology.target.user),
                    format!(
                        "  HDI Containers: {}",
                        if hana_instances.is_empty() {
                            "(none)".to_owned()
                        } else {
                            hana_instances.join(", ")
                        }
                    ),
                    format!("  Seeded Tables:  {}", tables.len()),
                    "  Vector Engine:  ENABLED (SAP_DOCS_VECTORS)".to_owned(),
                ],
                false,
            )
        }
        "tables" | "t" => {
            let tables = all_tables_with_workspace(files, topology);
            if want_json {
                let doc = json!({
                    "tables": tables.iter().map(|(schema, t)| json!({
                        "schema": schema,
                        "tableName": t.name,
                        "columnCount": t.columns.len(),
                        "rowCount": t.rows.len()
                    })).collect::<Vec<_>>()
                });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            let mut lines = vec![format!(
                "{:<20} {:<28} {:<10} {}",
                "SCHEMA", "TABLE_NAME", "COLUMNS", "ROWS"
            )];
            for (schema, t) in tables {
                lines.push(format!(
                    "{:<20} {:<28} {:<10} {}",
                    schema,
                    t.name,
                    t.columns.len(),
                    t.rows.len()
                ));
            }
            (0, lines, false)
        }
        "inspectTable" | "inspecttable" | "it" => {
            let table_name = extract_arg(&args[1..], &["--table", "-t"]);
            let Some(table_name) = table_name else {
                return (
                    1,
                    vec!["Usage: hana-cli inspectTable <table-name> [--format json]".to_owned()],
                    false,
                );
            };
            let tables = all_tables_with_workspace(files, topology);
            let found = tables
                .iter()
                .find(|(_, t)| t.name.eq_ignore_ascii_case(table_name));
            let Some((schema, table)) = found else {
                return (
                    1,
                    vec![format!(
                        "Table '{table_name}' not found in SAP HANA Cloud sandbox. Run 'hana-cli tables' to list available tables."
                    )],
                    false,
                );
            };

            let cols_meta: Vec<Value> = table
                .columns
                .iter()
                .enumerate()
                .map(|(i, col)| {
                    json!({
                        "position": i + 1,
                        "columnName": col,
                        "dataType": infer_hana_type(table, col),
                        "nullable": i > 0
                    })
                })
                .collect();

            if want_json {
                let doc = json!({
                    "schema": schema,
                    "tableName": table.name,
                    "tableType": "COLUMN",
                    "rowCount": table.rows.len(),
                    "columns": cols_meta
                });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }

            let mut lines = vec![
                format!("Table:  {schema}.{}", table.name),
                format!("Type:   COLUMN STORE  |  Rows: {}", table.rows.len()),
                format!(
                    "{:<6} {:<20} {:<16} {}",
                    "POS", "COLUMN_NAME", "DATA_TYPE", "SAMPLE"
                ),
            ];
            for (i, col) in table.columns.iter().enumerate() {
                let sample = table
                    .rows
                    .first()
                    .and_then(|r| r.get(col))
                    .map(format_cell)
                    .unwrap_or_else(|| "NULL".to_owned());
                lines.push(format!(
                    "{:<6} {:<20} {:<16} {}",
                    i + 1,
                    col,
                    infer_hana_type(table, col),
                    truncate(&sample, 40)
                ));
            }
            (0, lines, false)
        }
        "inspectView" | "inspectview" | "iv" => {
            let view_name = extract_arg(&args[1..], &["--view", "-v"]);
            let Some(view_name) = view_name else {
                return (
                    1,
                    vec!["Usage: hana-cli inspectView -v <view-name> [-o cds|sql|json]".to_owned()],
                    false,
                );
            };
            let Some(view) = resolve_inspected_view(view_name, files, topology) else {
                return (
                    1,
                    vec![format!(
                        "View '{view_name}' not found in SAP HANA Cloud sandbox. Run 'hana-cli views' to list available views."
                    )],
                    false,
                );
            };
            let output_mode = extract_flag_only(&args[1..], &["--output", "-o", "--format", "-f"])
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| if want_json { "json".to_owned() } else { "tbl".to_owned() });

            match output_mode.as_str() {
                "cds" => (0, format_view_as_cds(&view), false),
                "sql" | "ddl" => (0, format_view_as_sql(&view), false),
                "json" => {
                    let cols_json: Vec<Value> = view
                        .columns
                        .iter()
                        .enumerate()
                        .map(|(i, c)| {
                            json!({
                                "position": i + 1,
                                "columnName": c.name,
                                "dataType": c.hana_type,
                                "cdsType": c.cds_type,
                                "isKey": c.is_key,
                            })
                        })
                        .collect();
                    let doc = json!({
                        "schema": view.schema,
                        "viewName": view.name,
                        "viewType": view.view_type,
                        "baseTable": view.base_table,
                        "columns": cols_json,
                    });
                    let pretty =
                        serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                    (0, pretty.lines().map(str::to_owned).collect(), true)
                }
                _ => {
                    let mut lines = vec![
                        format!("View:   {}.{}", view.schema, view.name),
                        format!("Type:   {}  |  Source: {}", view.view_type, view.base_table),
                        format!(
                            "{:<6} {:<20} {:<18} {}",
                            "POS", "COLUMN_NAME", "HANA_TYPE", "CDS_TYPE"
                        ),
                    ];
                    for (i, c) in view.columns.iter().enumerate() {
                        lines.push(format!(
                            "{:<6} {:<20} {:<18} {}",
                            i + 1,
                            c.name,
                            c.hana_type,
                            c.cds_type
                        ));
                    }
                    (0, lines, false)
                }
            }
        }
        "querySimple" | "querysimple" | "qs" => {
            let query = extract_arg(&args[1..], &["--query", "-q"]);
            let Some(sql) = query else {
                return (
                    1,
                    vec!["Usage: hana-cli querySimple \"SELECT * FROM /DMO/FLIGHT\"".to_owned()],
                    false,
                );
            };
            let cleaned_sql = strip_sql_inline_comment(sql);
            run_simple_sql(&cleaned_sql, files, topology, want_json)
        }
        "connect" | "c" => {
            let region = topology
                .active_subaccount()
                .map(|s| s.region.as_str())
                .unwrap_or("eu10");
            let default_host = format!("simulated-sandbox-hana.{region}.hanacloud.ondemand.com");
            let host = extract_flag_only(&args[1..], &["--host", "--server"])
                .unwrap_or(default_host.as_str());
            let port = extract_flag_only(&args[1..], &["--port"]).unwrap_or("443");
            let user = extract_flag_only(&args[1..], &["--user", "-u"])
                .unwrap_or(topology.target.user.as_str());
            if want_json {
                let doc = json!({
                    "status": "CONNECTED",
                    "host": host,
                    "port": port,
                    "user": user,
                    "defaultSchema": "DMO_FLIGHT",
                    "encrypt": true,
                    "platform": "SAP Business AI Platform"
                });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            (
                0,
                vec![
                    format!("Connected to SAP HANA Cloud ({host}:{port}) as '{user}' ... OK"),
                    "  Default Schema: DMO_FLIGHT".to_owned(),
                    "  TLS Encryption: enabled (simulated sandbox)".to_owned(),
                ],
                false,
            )
        }
        "connectViaServiceKey" | "connectviaservicekey" | "csk" => {
            let region = topology
                .active_subaccount()
                .map(|s| s.region.as_str())
                .unwrap_or("eu10");
            let instance = extract_arg(&args[1..], &["--instance", "-i", "--service"])
                .unwrap_or("bookshop-hana");
            let key_name = extract_flag_only(&args[1..], &["--key", "-k"]).unwrap_or("default-key");
            let schema = format!("SIM_{}", instance.to_ascii_uppercase().replace('-', "_"));
            let host = format!("simulated-sandbox-hana.{region}.hanacloud.ondemand.com");
            let hdi_user = format!("simulated-sandbox-hdi-user-{instance}");
            if want_json {
                let doc = json!({
                    "status": "CONNECTED",
                    "method": "serviceKey",
                    "instance": instance,
                    "serviceKey": key_name,
                    "host": host,
                    "port": 443,
                    "schema": schema,
                    "user": hdi_user,
                    "platform": "SAP Business AI Platform"
                });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            (
                0,
                vec![
                    format!(
                        "Connected to SAP HANA Cloud via service key '{key_name}' for instance '{instance}' ... OK"
                    ),
                    format!("  Host:   {host}:443"),
                    format!("  Schema: {schema}"),
                    format!("  User:   {hdi_user}"),
                ],
                false,
            )
        }
        "schemas" | "schema" | "s" => {
            let tables = all_tables_with_workspace(files, topology);
            let mut stats: BTreeMap<String, (usize, usize)> = BTreeMap::new();
            for (schema, table) in &tables {
                let entry = stats.entry(schema.clone()).or_insert((0, 0));
                entry.0 += 1;
                entry.1 += table.rows.len();
            }
            if let Some(space) = topology.active_space() {
                for inst in &space.service_instances {
                    if inst.service == "hana" || inst.service == "hana-cloud" {
                        let schema =
                            format!("SIM_{}", inst.name.to_ascii_uppercase().replace('-', "_"));
                        stats.entry(schema).or_insert((0, 0));
                    }
                }
            }
            if want_json {
                let schema_list: Vec<Value> = stats
                    .iter()
                    .map(|(name, (table_count, row_count))| {
                        json!({
                            "schemaName": name,
                            "schemaOwner": "DBADMIN",
                            "hasPrivileges": true,
                            "tableCount": table_count,
                            "rowCount": row_count
                        })
                    })
                    .collect();
                let doc = json!({ "schemas": schema_list });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            let mut lines = vec![format!(
                "{:<24} {:<12} {:<10} {}",
                "SCHEMA_NAME", "OWNER", "TABLES", "ROWS"
            )];
            for (name, (table_count, row_count)) in stats {
                lines.push(format!(
                    "{:<24} {:<12} {:<10} {}",
                    name, "DBADMIN", table_count, row_count
                ));
            }
            (0, lines, false)
        }
        "views" | "v" => {
            let schema_filter = extract_flag_only(&args[1..], &["--schema", "-s"]);
            let views: Vec<_> = all_views_with_workspace(files, topology)
                .into_iter()
                .filter(|(schema, _, _, _)| {
                    schema_filter.is_none_or(|f| schema.eq_ignore_ascii_case(f))
                })
                .collect();
            if want_json {
                let list: Vec<Value> = views
                    .iter()
                    .map(|(schema, name, kind, base)| {
                        json!({
                            "schema": schema,
                            "viewName": name,
                            "viewType": kind,
                            "baseTable": base,
                            "isValid": true
                        })
                    })
                    .collect();
                let doc = json!({ "views": list });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            let mut lines = vec![format!(
                "{:<20} {:<24} {:<18} {}",
                "SCHEMA", "VIEW_NAME", "VIEW_TYPE", "BASE_TABLE"
            )];
            for (schema, name, kind, base) in views {
                lines.push(format!("{:<20} {:<24} {:<18} {}", schema, name, kind, base));
            }
            (0, lines, false)
        }
        "procedures" | "procs" | "p" => {
            let schema_filter = extract_flag_only(&args[1..], &["--schema", "-s"]);
            let procs: Vec<_> = all_procedures_with_workspace(files, topology)
                .into_iter()
                .filter(|(schema, _, _, _)| {
                    schema_filter.is_none_or(|f| schema.eq_ignore_ascii_case(f))
                })
                .collect();
            if want_json {
                let list: Vec<Value> = procs
                    .iter()
                    .map(|(schema, name, lang, mode)| {
                        json!({
                            "schema": schema,
                            "procedureName": name,
                            "language": lang,
                            "sqlSecurity": mode,
                            "isValid": true
                        })
                    })
                    .collect();
                let doc = json!({ "procedures": list });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            let mut lines = vec![format!(
                "{:<20} {:<28} {:<14} {}",
                "SCHEMA", "PROCEDURE_NAME", "LANGUAGE", "MODE"
            )];
            for (schema, name, lang, mode) in procs {
                lines.push(format!("{:<20} {:<28} {:<14} {}", schema, name, lang, mode));
            }
            (0, lines, false)
        }
        "healthCheck" | "healthcheck" | "hc" => {
            let tables = all_seed_tables();
            let total_rows: usize = tables.iter().map(|(_, t)| t.rows.len()).sum();
            let hana_count = topology
                .active_space()
                .map(|sp| {
                    sp.service_instances
                        .iter()
                        .filter(|s| s.service == "hana" || s.service == "hana-cloud")
                        .count()
                })
                .unwrap_or(0);
            let checks = vec![
                json!({ "name": "Database Connectivity", "status": "OK", "detail": "TLS 1.3 sandbox connection active" }),
                json!({ "name": "Column Store Memory", "status": "OK", "detail": "2.4 GiB / 16.0 GiB allocated (15%)" }),
                json!({ "name": "SAP HANA Cloud Vector Engine", "status": "OK", "detail": "REAL_VECTOR & COSINE_SIMILARITY ready" }),
                json!({ "name": "Seeded Schemas & Tables", "status": "OK", "detail": format!("{} tables ({} rows) healthy", tables.len(), total_rows) }),
                json!({ "name": "HDI Container Instances", "status": "OK", "detail": format!("{hana_count} active instance(s)") }),
            ];
            if want_json {
                let doc = json!({
                    "status": "HEALTHY",
                    "database": "SAP HANA Cloud",
                    "checks": checks
                });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            let mut lines = vec![
                "SAP HANA Cloud Health Check: HEALTHY".to_owned(),
                format!("{:<32} {:<8} {}", "CHECK", "STATUS", "DETAIL"),
            ];
            for c in &checks {
                lines.push(format!(
                    "{:<32} {:<8} {}",
                    c["name"].as_str().unwrap_or(""),
                    c["status"].as_str().unwrap_or(""),
                    c["detail"].as_str().unwrap_or("")
                ));
            }
            (0, lines, false)
        }
        "import" | "imp" => {
            let table_name = extract_flag_only(&args[1..], &["--table", "-t"]).unwrap_or("Books");
            let file_path = extract_flag_only(&args[1..], &["--filename", "--file"])
                .or_else(|| extract_arg(&args[1..], &["--filename", "--file"]));
            let (imported_rows, source_desc) = if let Some(path) = file_path {
                let norm = path
                    .trim_start_matches("/workspace/")
                    .trim_start_matches("./")
                    .to_ascii_lowercase();
                if let Some(ws) = files.iter().find(|f| {
                    let l = f.name.to_ascii_lowercase();
                    l == norm || l.ends_with(&format!("/{norm}"))
                }) {
                    let rows = if ws.name.ends_with(".json") {
                        if let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(&ws.content) {
                            arr.len()
                        } else {
                            1
                        }
                    } else {
                        ws.content
                            .lines()
                            .filter(|l| !l.trim().is_empty())
                            .count()
                            .saturating_sub(1)
                            .max(1)
                    };
                    (rows, ws.name.clone())
                } else {
                    (5, path.to_owned())
                }
            } else {
                (5, "sandbox-dataset.csv".to_owned())
            };
            if want_json {
                let doc = json!({
                    "status": "IMPORTED",
                    "table": table_name,
                    "source": source_desc,
                    "rowsImported": imported_rows,
                    "mode": "simulated-in-memory"
                });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            (
                0,
                vec![format!(
                    "Imported {imported_rows} row(s) from '{source_desc}' into SAP HANA Cloud table '{table_name}' (in-memory sandbox) ... OK"
                )],
                false,
            )
        }
        "export" | "exp" => {
            let table_name = extract_arg(&args[1..], &["--table", "-t"]).unwrap_or("/DMO/FLIGHT");
            let tables = all_tables_with_workspace(files, topology);
            let Some((schema, table)) = tables
                .iter()
                .find(|(_, t)| t.name.eq_ignore_ascii_case(table_name))
            else {
                return (
                    1,
                    vec![format!(
                        "Table '{table_name}' not found in SAP HANA Cloud sandbox. Run 'hana-cli tables' to list available tables."
                    )],
                    false,
                );
            };
            if want_json {
                let doc = json!({
                    "schema": schema,
                    "tableName": table.name,
                    "rowCount": table.rows.len(),
                    "rows": table.rows
                });
                let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
                return (0, pretty.lines().map(str::to_owned).collect(), true);
            }
            let mut lines = vec![table.columns.join(",")];
            for row in &table.rows {
                let csv_row: Vec<String> = table
                    .columns
                    .iter()
                    .map(|c| {
                        let cell = row.get(c).map(format_cell).unwrap_or_default();
                        if cell.contains(',') || cell.contains('"') {
                            format!("\"{}\"", cell.replace('"', "\"\""))
                        } else {
                            cell
                        }
                    })
                    .collect();
                lines.push(csv_row.join(","));
            }
            (0, lines, false)
        }
        other => (
            1,
            vec![format!(
                "Unsupported 'hana-cli' command '{other}'. Supported: version, status, connect, connectViaServiceKey, schemas, tables, views, procedures, inspectTable, inspectView, querySimple, healthCheck, import, export."
            )],
            false,
        ),
    }
}

fn extract_flag_only<'a>(args: &'a [String], flags: &[&str]) -> Option<&'a str> {
    for (idx, a) in args.iter().enumerate() {
        for f in flags {
            if a == f {
                return args.get(idx + 1).map(String::as_str);
            }
            if let Some(rest) = a.strip_prefix(&format!("{f}=")) {
                return Some(rest);
            }
        }
    }
    None
}

fn extract_arg<'a>(args: &'a [String], flags: &[&str]) -> Option<&'a str> {
    for (idx, a) in args.iter().enumerate() {
        for f in flags {
            if a == f {
                return args.get(idx + 1).map(String::as_str);
            }
            if let Some(rest) = a.strip_prefix(&format!("{f}=")) {
                return Some(rest);
            }
        }
    }
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if a == "--format" || a == "-f" || a == "-o" || a == "--output" {
            skip = true;
            continue;
        }
        if a.starts_with('-') {
            continue;
        }
        return Some(a.as_str());
    }
    None
}

fn format_cell(v: &Value) -> String {
    match v {
        Value::Null => "NULL".to_owned(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

fn run_simple_sql(
    sql: &str,
    files: &[WorkspaceFile],
    topology: &PlatformTopology,
    want_json: bool,
) -> (i32, Vec<String>, bool) {
    let cleaned = sql.trim().trim_end_matches(';').trim();
    let upper = cleaned.to_ascii_uppercase();
    if !upper.starts_with("SELECT ") {
        return (
            1,
            vec![
                "hana-cli querySimple only supports read-only SELECT queries in the sandbox."
                    .to_owned(),
            ],
            false,
        );
    }
    let Some(from_idx) = upper.find(" FROM ") else {
        return (
            1,
            vec!["Invalid SQL syntax: expected 'SELECT <cols> FROM <table>'.".to_owned()],
            false,
        );
    };

    let mut select_part = cleaned[7..from_idx].trim();
    let mut limit: Option<usize> = None;

    // Optional SAP HANA TOP n
    let select_upper = select_part.to_ascii_uppercase();
    if select_upper.starts_with("TOP ") {
        let rest = select_part[4..].trim();
        if let Some((num_str, remainder)) = rest.split_once(char::is_whitespace)
            && let Ok(n) = num_str.parse::<usize>()
        {
            limit = Some(n);
            select_part = remainder.trim();
        }
    }

    let after_from = cleaned[from_idx + 6..].trim();
    let after_upper = after_from.to_ascii_uppercase();

    // Locate WHERE / ORDER BY / LIMIT boundaries
    let where_pos = after_upper.find(" WHERE ");
    let order_pos = after_upper.find(" ORDER BY ");
    let limit_pos = after_upper.find(" LIMIT ");

    let table_end = [where_pos, order_pos, limit_pos]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(after_from.len());
    let raw_table = after_from[..table_end]
        .trim()
        .trim_matches('"')
        .trim_matches('`');
    let table_lookup = raw_table
        .rsplit_once('.')
        .map(|(_, t)| t.trim_matches('"'))
        .unwrap_or(raw_table);

    let tables = all_tables_with_workspace(files, topology);
    let Some((_, table)) = tables
        .iter()
        .find(|(_, t)| t.name.eq_ignore_ascii_case(table_lookup))
    else {
        return (
            1,
            vec![format!(
                "SQL error: table '{raw_table}' does not exist in SAP HANA Cloud sandbox."
            )],
            false,
        );
    };

    let where_clause = where_pos.map(|wp| {
        let end = [order_pos, limit_pos]
            .into_iter()
            .flatten()
            .filter(|&p| p > wp)
            .min()
            .unwrap_or(after_from.len());
        after_from[wp + 7..end].trim()
    });

    let order_clause = order_pos.map(|op| {
        let end = limit_pos.filter(|&p| p > op).unwrap_or(after_from.len());
        after_from[op + 10..end].trim()
    });

    if let Some(lp) = limit_pos {
        let lim_str = after_from[lp + 7..].trim();
        if let Ok(n) = lim_str.parse::<usize>() {
            limit = Some(n);
        }
    }

    // Filter rows
    let mut rows: Vec<&std::collections::BTreeMap<String, Value>> = table
        .rows
        .iter()
        .filter(|row| match where_clause {
            Some(clause) => eval_where(row, clause),
            None => true,
        })
        .collect();

    // Sort rows
    if let Some(order) = order_clause {
        let mut parts = order.split_whitespace();
        if let Some(col_raw) = parts.next() {
            let desc = parts.next().is_some_and(|d| d.eq_ignore_ascii_case("DESC"));
            let col_key = resolve_col_name(table, col_raw.trim_matches('"'));
            rows.sort_by(|a, b| {
                let va = a.get(&col_key);
                let vb = b.get(&col_key);
                let cmp = cmp_opt_val(va, vb);
                if desc { cmp.reverse() } else { cmp }
            });
        }
    }

    if let Some(n) = limit {
        rows.truncate(n);
    }

    // Handle SELECT COUNT(*)
    if select_part.eq_ignore_ascii_case("COUNT(*)") {
        let count = rows.len();
        if want_json {
            let pretty =
                serde_json::to_string_pretty(&json!([{ "COUNT(*)": count }])).unwrap_or_default();
            return (0, pretty.lines().map(str::to_owned).collect(), true);
        }
        return (0, vec!["COUNT(*)".to_owned(), format!("{count}")], false);
    }

    let selected_cols: Vec<String> = if select_part == "*" {
        table.columns.clone()
    } else {
        select_part
            .split(',')
            .map(|c| resolve_col_name(table, c.trim().trim_matches('"')))
            .collect()
    };

    if want_json {
        let json_rows: Vec<Value> = rows
            .iter()
            .map(|r| {
                let mut map = serde_json::Map::new();
                for col in &selected_cols {
                    map.insert(col.clone(), r.get(col).cloned().unwrap_or(Value::Null));
                }
                Value::Object(map)
            })
            .collect();
        let pretty = serde_json::to_string_pretty(&json_rows).unwrap_or_else(|_| "[]".to_owned());
        return (0, pretty.lines().map(str::to_owned).collect(), true);
    }

    let mut widths: Vec<usize> = selected_cols.iter().map(|c| c.len().max(6)).collect();
    let formatted_rows: Vec<Vec<String>> = rows
        .iter()
        .map(|r| {
            selected_cols
                .iter()
                .enumerate()
                .map(|(i, col)| {
                    let s = truncate(
                        &r.get(col)
                            .map(format_cell)
                            .unwrap_or_else(|| "NULL".to_owned()),
                        32,
                    );
                    if s.len() > widths[i] {
                        widths[i] = s.len();
                    }
                    s
                })
                .collect()
        })
        .collect();

    let header = selected_cols
        .iter()
        .enumerate()
        .map(|(i, c)| format!("{:<width$}", c, width = widths[i]))
        .collect::<Vec<_>>()
        .join("  ");
    let mut lines = vec![header];
    for r in formatted_rows {
        let line = r
            .iter()
            .enumerate()
            .map(|(i, c)| format!("{:<width$}", c, width = widths[i]))
            .collect::<Vec<_>>()
            .join("  ");
        lines.push(line);
    }
    lines.push(format!("({} row(s) returned)", rows.len()));
    (0, lines, false)
}

fn resolve_col_name(table: &SeedTable, candidate: &str) -> String {
    table
        .columns
        .iter()
        .find(|c| c.eq_ignore_ascii_case(candidate))
        .cloned()
        .unwrap_or_else(|| candidate.to_owned())
}

fn split_sql_logical<'a>(clause: &'a str, keyword: &str) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let bytes = clause.as_bytes();
    let kw_upper = keyword.to_ascii_uppercase();
    let kw_len = kw_upper.len();
    let mut in_single = false;
    let mut in_double = false;
    let mut last = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if !in_single && !in_double && i + kw_len <= bytes.len() {
            let slice = &clause[i..i + kw_len];
            if slice.eq_ignore_ascii_case(&kw_upper) {
                let prev_ok = i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b')';
                let next_ok = i + kw_len == bytes.len()
                    || bytes[i + kw_len].is_ascii_whitespace()
                    || bytes[i + kw_len] == b'(';
                if prev_ok && next_ok {
                    parts.push(clause[last..i].trim());
                    i += kw_len;
                    last = i;
                    continue;
                }
            }
        }
        i += 1;
    }
    parts.push(clause[last..].trim());
    parts
}

fn sql_like_match(value: &str, pattern: &str) -> bool {
    let v: Vec<char> = value.to_ascii_lowercase().chars().collect();
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let mut dp = vec![vec![false; p.len() + 1]; v.len() + 1];
    dp[0][0] = true;
    for j in 1..=p.len() {
        if p[j - 1] == '%' {
            dp[0][j] = dp[0][j - 1];
        }
    }
    for i in 1..=v.len() {
        for j in 1..=p.len() {
            if p[j - 1] == '%' {
                dp[i][j] = dp[i - 1][j] || dp[i][j - 1];
            } else if p[j - 1] == '_' || p[j - 1] == v[i - 1] {
                dp[i][j] = dp[i - 1][j - 1];
            }
        }
    }
    dp[v.len()][p.len()]
}

fn eval_where(row: &std::collections::BTreeMap<String, Value>, clause: &str) -> bool {
    let or_parts = split_sql_logical(clause, "OR");
    if or_parts.len() > 1 {
        return or_parts.iter().any(|p| eval_where(row, p));
    }
    let and_parts = split_sql_logical(clause, "AND");
    if and_parts.len() > 1 {
        return and_parts.iter().all(|p| eval_where(row, p));
    }

    let trimmed = clause.trim().trim_matches(|c| c == '(' || c == ')').trim();
    let upper = trimmed.to_ascii_uppercase();

    // Handle `NOT LIKE` and `LIKE`
    if let Some(pos) = upper.find(" NOT LIKE ") {
        let col_name = trimmed[..pos].trim().trim_matches('"');
        let pat = trimmed[pos + " NOT LIKE ".len()..]
            .trim()
            .trim_matches('\'')
            .trim_matches('"');
        let Some(val) = row
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(col_name))
            .map(|(_, v)| v)
        else {
            return false;
        };
        return !sql_like_match(&format_cell(val), pat);
    }
    if let Some(pos) = upper.find(" LIKE ") {
        let col_name = trimmed[..pos].trim().trim_matches('"');
        let pat = trimmed[pos + " LIKE ".len()..]
            .trim()
            .trim_matches('\'')
            .trim_matches('"');
        let Some(val) = row
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(col_name))
            .map(|(_, v)| v)
        else {
            return false;
        };
        return sql_like_match(&format_cell(val), pat);
    }

    for (op_str, op_kind) in [
        ("!=", "ne"),
        ("<>", "ne"),
        (">=", "ge"),
        ("<=", "le"),
        ("=", "eq"),
        (">", "gt"),
        ("<", "lt"),
    ] {
        if let Some((lhs, rhs)) = trimmed.split_once(op_str) {
            let col_name = lhs.trim().trim_matches('"');
            let rhs_clean = rhs.trim().trim_matches('\'').trim_matches('"');
            let val = row
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(col_name))
                .map(|(_, v)| v);
            let Some(val) = val else {
                return false;
            };
            return match op_kind {
                "eq" => match_eq(val, rhs_clean),
                "ne" => !match_eq(val, rhs_clean),
                "gt" => cmp_val_str(val, rhs_clean) == std::cmp::Ordering::Greater,
                "ge" => cmp_val_str(val, rhs_clean) != std::cmp::Ordering::Less,
                "lt" => cmp_val_str(val, rhs_clean) == std::cmp::Ordering::Less,
                "le" => cmp_val_str(val, rhs_clean) != std::cmp::Ordering::Greater,
                _ => true,
            };
        }
    }
    true
}

fn match_eq(val: &Value, rhs: &str) -> bool {
    match val {
        Value::String(s) => s.eq_ignore_ascii_case(rhs),
        Value::Number(n) => {
            if let Ok(r) = rhs.parse::<f64>() {
                (n.as_f64().unwrap_or(0.0) - r).abs() <= 1e-9
            } else {
                n.to_string() == rhs
            }
        }
        Value::Bool(b) => rhs.eq_ignore_ascii_case(if *b { "true" } else { "false" }),
        Value::Null => rhs.eq_ignore_ascii_case("null"),
        _ => serde_json::to_string(val).is_ok_and(|s| s == rhs),
    }
}

fn cmp_val_str(val: &Value, rhs: &str) -> std::cmp::Ordering {
    if let (Some(a), Ok(b)) = (val.as_f64(), rhs.parse::<f64>()) {
        return a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal);
    }
    format_cell(val).cmp(&rhs.to_owned())
}

fn cmp_opt_val(a: Option<&Value>, b: Option<&Value>) -> std::cmp::Ordering {
    match (a, b) {
        (Some(Value::Number(x)), Some(Value::Number(y))) => x
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&y.as_f64().unwrap_or(0.0))
            .unwrap_or(std::cmp::Ordering::Equal),
        (Some(x), Some(y)) => format_cell(x).cmp(&format_cell(y)),
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (None, None) => std::cmp::Ordering::Equal,
    }
}
