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

fn seeded_views() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
    vec![
        (
            "DMO_FLIGHT",
            "ZI_FLIGHT_ANALYTICS",
            "CALCULATION VIEW",
            "/DMO/FLIGHT",
        ),
        ("DMO_FLIGHT", "ZI_TRAVEL_SUMMARY", "SQL VIEW", "/DMO/TRAVEL"),
        (
            "SIM_BOOKSHOP_HANA",
            "CATALOGSERVICE_BOOKS",
            "CDS VIEW ENTITY",
            "Books",
        ),
        (
            "SIM_VECTOR_ENGINE",
            "V_SEMANTIC_DOCS",
            "VECTOR VIEW",
            "SAP_DOCS_VECTORS",
        ),
    ]
}

fn all_seed_tables() -> Vec<(&'static str, SeedTable)> {
    let mut tables = Vec::new();
    for t in dmo_seed_tables() {
        tables.push(("DMO_FLIGHT", t));
    }
    for t in bookshop_seed_tables() {
        tables.push(("SIM_BOOKSHOP_HANA", t));
    }
    tables.push(("SIM_VECTOR_ENGINE", hana_vector_seed_table()));
    tables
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
    let want_json = args.iter().any(|a| a == "--json" || a == "--format=json")
        || args
            .windows(2)
            .any(|w| (w[0] == "--format" || w[0] == "-f" || w[0] == "-o") && w[1] == "json");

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
                "  hana-cli inspectTable <name> [--format json]".to_owned(),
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
            let tables = all_seed_tables();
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
                "{:<20} {:<22} {:<10} {}",
                "SCHEMA", "TABLE_NAME", "COLUMNS", "ROWS"
            )];
            for (schema, t) in tables {
                lines.push(format!(
                    "{:<20} {:<22} {:<10} {}",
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
            let tables = all_seed_tables();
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
            run_simple_sql(&cleaned_sql, want_json)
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
            let tables = all_seed_tables();
            let mut stats: BTreeMap<String, (usize, usize)> = BTreeMap::new();
            for (schema, table) in &tables {
                let entry = stats.entry((*schema).to_owned()).or_insert((0, 0));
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
            let views: Vec<_> = seeded_views()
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
            let tables = all_seed_tables();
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
                "Unsupported 'hana-cli' command '{other}'. Supported: version, status, connect, connectViaServiceKey, schemas, tables, views, inspectTable, querySimple, healthCheck, import, export."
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
        if a == "--format" || a == "-f" || a == "-o" {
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

fn run_simple_sql(sql: &str, want_json: bool) -> (i32, Vec<String>, bool) {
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

    let tables = all_seed_tables();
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
            let col_key = resolve_col_name(table, col_raw);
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

fn eval_where(row: &std::collections::BTreeMap<String, Value>, clause: &str) -> bool {
    for (op_str, op_kind) in [
        ("!=", "ne"),
        ("<>", "ne"),
        (">=", "ge"),
        ("<=", "le"),
        ("=", "eq"),
        (">", "gt"),
        ("<", "lt"),
    ] {
        if let Some((lhs, rhs)) = clause.split_once(op_str) {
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
