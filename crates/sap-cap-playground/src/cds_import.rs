//! `cds import` converter: transforms OData V2/V4 EDMX XML or OpenAPI 3.x JSON/YAML
//! specifications into clean CAP CDS external service definitions (`srv/external/<Name>.cds`).

use sap_playground_core::{DiagnosticSeverity, PlaygroundDiagnostic};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapImportResult {
    pub ok: bool,
    pub cds_file_name: String,
    pub cds_content: String,
    pub entities: Vec<String>,
    pub diagnostics: Vec<PlaygroundDiagnostic>,
}

/// Convert an external OData V2/V4 EDMX XML or OpenAPI 3.x JSON/YAML file into a CAP CDS
/// external service definition (`srv/external/<Name>.cds`).
pub fn import_external_service(file_name: &str, content: &str) -> CapImportResult {
    let trimmed = content.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return error_result(
            file_name,
            "CDS_IMPORT_EMPTY",
            "External service specification is empty.",
        );
    }

    let lower_name = file_name.to_ascii_lowercase();
    if trimmed.starts_with('<') || lower_name.ends_with(".edmx") || lower_name.ends_with(".xml") {
        import_edmx(file_name, trimmed)
    } else if trimmed.starts_with('{')
        || lower_name.ends_with(".json")
        || lower_name.ends_with(".yaml")
        || lower_name.ends_with(".yml")
        || trimmed.starts_with("openapi:")
        || trimmed.starts_with("swagger:")
        || trimmed.starts_with("---")
    {
        import_openapi(file_name, trimmed, &lower_name)
    } else if let Ok(val) = serde_yaml::from_str::<Value>(trimmed)
        && val.is_object()
        && (val.get("openapi").is_some()
            || val.get("swagger").is_some()
            || val.get("components").is_some()
            || val.get("definitions").is_some())
    {
        import_openapi_value(file_name, &val)
    } else {
        error_result(
            file_name,
            "CDS_IMPORT_UNSUPPORTED_FORMAT",
            "Unsupported external service format. Provide OData V2/V4 EDMX XML or OpenAPI 3.x JSON/YAML for SAP Business AI Platform CAP import.",
        )
    }
}

fn error_result(file_name: &str, code: &str, message: impl Into<String>) -> CapImportResult {
    CapImportResult {
        ok: false,
        cds_file_name: String::new(),
        cds_content: String::new(),
        entities: Vec::new(),
        diagnostics: vec![PlaygroundDiagnostic {
            code: code.to_owned(),
            severity: DiagnosticSeverity::Error,
            message: message.into(),
            file: file_name.to_owned(),
            line: 1,
            column: 1,
            end_line: None,
            end_column: None,
            quick_fix: None,
        }],
    }
}

// ---------------------------------------------------------------------------
// OData V2 / V4 EDMX XML Importer
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct ImportedEntity {
    name: String,
    keys: BTreeSet<String>,
    fields: Vec<ImportedField>,
}

#[derive(Debug)]
struct ImportedField {
    name: String,
    is_key: bool,
    cds_type: String,
    not_null: bool,
}

fn import_edmx(file_name: &str, xml: &str) -> CapImportResult {
    let tags = scan_xml_tags(xml);
    if tags.is_empty() {
        return error_result(
            file_name,
            "CDS_IMPORT_EDMX_INVALID",
            "Could not find valid EDMX XML tags in external service file.",
        );
    }

    let mut namespace: Option<String> = None;
    let mut entities: Vec<ImportedEntity> = Vec::new();
    let mut complex_types: Vec<ImportedEntity> = Vec::new();
    // OData V2 Association lookup: (assoc_name, role) -> (entity_type, is_many)
    let mut v2_assoc_ends: BTreeMap<(String, String), (String, bool)> = BTreeMap::new();

    let mut cur_assoc_name: Option<String> = None;
    for tag in &tags {
        let local = xml_local_name(&tag.name);
        if tag.is_closing {
            if local.eq_ignore_ascii_case("Association") {
                cur_assoc_name = None;
            }
            continue;
        }
        if local.eq_ignore_ascii_case("Schema")
            && namespace.is_none()
            && let Some(ns) = tag.attr("Namespace")
        {
            namespace = Some(ns.to_owned());
        } else if local.eq_ignore_ascii_case("Association") {
            cur_assoc_name = tag.attr("Name").map(ToOwned::to_owned);
        } else if local.eq_ignore_ascii_case("End")
            && let Some(aname) = &cur_assoc_name
            && let (Some(role), Some(etype)) = (tag.attr("Role"), tag.attr("Type"))
        {
            let is_many = tag.attr("Multiplicity").is_some_and(|m| m.contains('*'));
            let short = etype.rsplit('.').next().unwrap_or(etype).to_owned();
            v2_assoc_ends.insert((aname.clone(), role.to_owned()), (short, is_many));
        }
    }

    // Parse EntityType & ComplexType definitions
    let mut cur_entity: Option<ImportedEntity> = None;
    let mut cur_is_complex = false;
    let mut in_key = false;

    for tag in &tags {
        let local = xml_local_name(&tag.name);
        if tag.is_closing {
            if local.eq_ignore_ascii_case("Key") {
                in_key = false;
            } else if local.eq_ignore_ascii_case("EntityType") {
                if let Some(mut ent) = cur_entity.take() {
                    finalize_entity_keys(&mut ent);
                    entities.push(ent);
                }
            } else if local.eq_ignore_ascii_case("ComplexType")
                && let Some(ent) = cur_entity.take()
            {
                complex_types.push(ent);
                cur_is_complex = false;
            }
            continue;
        }

        if local.eq_ignore_ascii_case("EntityType") {
            if let Some(name) = tag.attr("Name") {
                cur_is_complex = false;
                cur_entity = Some(ImportedEntity {
                    name: sanitize_ident(name),
                    keys: BTreeSet::new(),
                    fields: Vec::new(),
                });
                if tag.is_self_closing
                    && let Some(ent) = cur_entity.take()
                {
                    entities.push(ent);
                }
            }
        } else if local.eq_ignore_ascii_case("ComplexType") {
            if let Some(name) = tag.attr("Name") {
                cur_is_complex = true;
                cur_entity = Some(ImportedEntity {
                    name: sanitize_ident(name),
                    keys: BTreeSet::new(),
                    fields: Vec::new(),
                });
                if tag.is_self_closing
                    && let Some(ent) = cur_entity.take()
                {
                    complex_types.push(ent);
                    cur_is_complex = false;
                }
            }
        } else if local.eq_ignore_ascii_case("Key") && cur_entity.is_some() && !tag.is_self_closing
        {
            in_key = true;
        } else if local.eq_ignore_ascii_case("PropertyRef") && in_key {
            if let (Some(ent), Some(kname)) = (&mut cur_entity, tag.attr("Name")) {
                ent.keys.insert(kname.to_owned());
            }
        } else if local.eq_ignore_ascii_case("Property") {
            if let (Some(ent), Some(pname)) = (&mut cur_entity, tag.attr("Name")) {
                let edm = tag.attr("Type").unwrap_or("Edm.String");
                let max_len = tag.attr("MaxLength");
                let prec = tag.attr("Precision");
                let scale = tag.attr("Scale");
                let nullable = tag.attr("Nullable");
                let cds_type = map_edm_to_cds_type(edm, max_len, prec, scale);
                let not_null =
                    !cur_is_complex && nullable.is_some_and(|n| n.eq_ignore_ascii_case("false"));
                ent.fields.push(ImportedField {
                    name: sanitize_ident(pname),
                    is_key: false,
                    cds_type,
                    not_null,
                });
            }
        } else if local.eq_ignore_ascii_case("NavigationProperty")
            && let (Some(ent), Some(nname)) = (&mut cur_entity, tag.attr("Name"))
        {
            let cds_type = if let Some(v4_type) = tag.attr("Type") {
                if let Some(inner) = v4_type
                    .strip_prefix("Collection(")
                    .and_then(|s| s.strip_suffix(')'))
                {
                    let target = sanitize_ident(inner.rsplit('.').next().unwrap_or(inner));
                    format!("Association to many {target}")
                } else {
                    let target = sanitize_ident(v4_type.rsplit('.').next().unwrap_or(v4_type));
                    format!("Association to {target}")
                }
            } else if let (Some(rel), Some(to_role)) =
                (tag.attr("Relationship"), tag.attr("ToRole"))
            {
                let rel_short = rel.rsplit('.').next().unwrap_or(rel).to_owned();
                if let Some((target, is_many)) = v2_assoc_ends.get(&(rel_short, to_role.to_owned()))
                {
                    if *is_many {
                        format!("Association to many {}", sanitize_ident(target))
                    } else {
                        format!("Association to {}", sanitize_ident(target))
                    }
                } else {
                    format!("Association to {}", sanitize_ident(to_role))
                }
            } else {
                "Association to String".to_owned()
            };
            ent.fields.push(ImportedField {
                name: sanitize_ident(nname),
                is_key: false,
                cds_type,
                not_null: false,
            });
        }
    }

    if entities.is_empty() && complex_types.is_empty() {
        return error_result(
            file_name,
            "CDS_IMPORT_NO_ENTITIES",
            "No <EntityType> or <ComplexType> definitions found in EDMX XML.",
        );
    }

    let service_name = derive_service_name(namespace.as_deref(), file_name);
    emit_cds_result(&service_name, &entities, &complex_types)
}

fn finalize_entity_keys(ent: &mut ImportedEntity) {
    for f in &mut ent.fields {
        if ent.keys.iter().any(|k| k.eq_ignore_ascii_case(&f.name)) {
            f.is_key = true;
            f.not_null = false; // key implies NOT NULL in CDS
        }
    }
}

fn map_edm_to_cds_type(
    edm: &str,
    max_len: Option<&str>,
    precision: Option<&str>,
    scale: Option<&str>,
) -> String {
    if let Some(inner) = edm
        .strip_prefix("Collection(")
        .and_then(|s| s.strip_suffix(')'))
    {
        return format!(
            "many {}",
            map_edm_to_cds_type(inner, max_len, precision, scale)
        );
    }
    match edm {
        "Edm.String" => match max_len.filter(|s| s.chars().all(|c| c.is_ascii_digit())) {
            Some(len) => format!("String({len})"),
            None => "String".to_owned(),
        },
        "Edm.Int32" => "Integer".to_owned(),
        "Edm.Int64" => "Integer64".to_owned(),
        "Edm.Int16" => "Int16".to_owned(),
        "Edm.Byte" | "Edm.SByte" => "UInt8".to_owned(),
        "Edm.Decimal" => match (precision, scale) {
            (Some(p), Some(s)) => format!("Decimal({p},{s})"),
            (Some(p), None) => format!("Decimal({p},2)"),
            _ => "Decimal(15,2)".to_owned(),
        },
        "Edm.Double" | "Edm.Single" => "Double".to_owned(),
        "Edm.Boolean" => "Boolean".to_owned(),
        "Edm.Date" => "Date".to_owned(),
        "Edm.TimeOfDay" | "Edm.Time" => "Time".to_owned(),
        "Edm.DateTime" => "DateTime".to_owned(),
        "Edm.DateTimeOffset" => "Timestamp".to_owned(),
        "Edm.Guid" => "UUID".to_owned(),
        "Edm.Binary" => "LargeBinary".to_owned(),
        other => sanitize_ident(other.rsplit('.').next().unwrap_or(other)),
    }
}

// ---------------------------------------------------------------------------
// OpenAPI 3.x / Swagger 2.0 JSON & YAML Importer
// ---------------------------------------------------------------------------

fn import_openapi(file_name: &str, src: &str, lower_name: &str) -> CapImportResult {
    let prefer_yaml = lower_name.ends_with(".yaml") || lower_name.ends_with(".yml");
    let root: Value = if prefer_yaml {
        match serde_yaml::from_str::<Value>(src) {
            Ok(v) => v,
            Err(e) => {
                return error_result(
                    file_name,
                    "CDS_IMPORT_OPENAPI_YAML",
                    format!("Invalid OpenAPI YAML specification: {e}"),
                );
            }
        }
    } else {
        match serde_json::from_str::<Value>(src) {
            Ok(v) => v,
            Err(json_err) => match serde_yaml::from_str::<Value>(src) {
                Ok(v) if v.is_object() => v,
                _ => {
                    return error_result(
                        file_name,
                        "CDS_IMPORT_OPENAPI_JSON",
                        format!("Invalid OpenAPI JSON/YAML specification: {json_err}"),
                    );
                }
            },
        }
    };
    import_openapi_value(file_name, &root)
}

fn import_openapi_value(file_name: &str, root: &Value) -> CapImportResult {
    let schemas = root
        .get("components")
        .and_then(|c| c.get("schemas"))
        .and_then(Value::as_object)
        .or_else(|| root.get("definitions").and_then(Value::as_object));

    let Some(schemas_map) = schemas else {
        return error_result(
            file_name,
            "CDS_IMPORT_NO_SCHEMAS",
            "OpenAPI specification does not contain 'components.schemas'.",
        );
    };

    let mut entities = Vec::new();
    for (schema_name, schema_val) in schemas_map {
        let Some(props) = schema_val.get("properties").and_then(Value::as_object) else {
            continue;
        };
        let required: BTreeSet<String> = schema_val
            .get("required")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default();

        let mut ent = ImportedEntity {
            name: sanitize_ident(schema_name),
            keys: BTreeSet::new(),
            fields: Vec::new(),
        };

        let mut has_explicit_id = false;
        for (prop_name, prop_def) in props {
            let clean_name = sanitize_ident(prop_name);
            let is_id = clean_name.eq_ignore_ascii_case("id")
                || clean_name.eq_ignore_ascii_case(&format!("{schema_name}id"))
                || clean_name.eq_ignore_ascii_case(&format!("{schema_name}_id"));
            if is_id {
                has_explicit_id = true;
            }
            let cds_type = map_openapi_schema_to_cds(prop_def);
            let is_req = required.contains(prop_name);
            ent.fields.push(ImportedField {
                name: clean_name,
                is_key: is_id,
                cds_type,
                not_null: is_req && !is_id,
            });
        }

        if !has_explicit_id && let Some(first) = ent.fields.first_mut() {
            first.is_key = true;
            first.not_null = false;
        }

        entities.push(ent);
    }

    if entities.is_empty() {
        return error_result(
            file_name,
            "CDS_IMPORT_NO_ENTITIES",
            "No object schemas with 'properties' found in OpenAPI 'components.schemas'.",
        );
    }

    let title = root
        .get("info")
        .and_then(|i| i.get("title"))
        .and_then(Value::as_str);
    let service_name = derive_service_name(title, file_name);
    emit_cds_result(&service_name, &entities, &[])
}

fn map_openapi_schema_to_cds(schema: &Value) -> String {
    if let Some(ref_str) = schema.get("$ref").and_then(Value::as_str) {
        let target = sanitize_ident(ref_str.rsplit('/').next().unwrap_or(ref_str));
        return format!("Association to {target}");
    }
    let stype = schema
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("string");
    let fmt = schema.get("format").and_then(Value::as_str).unwrap_or("");

    match stype {
        "string" => {
            if let Some(Value::Array(vals)) = schema.get("enum") {
                let items: Vec<String> = vals
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|v| format!("{};", sanitize_ident(v)))
                    .collect();
                if !items.is_empty() {
                    return format!("String enum {{ {} }}", items.join(" "));
                }
            }
            match fmt {
                "uuid" => "UUID".to_owned(),
                "date" => "Date".to_owned(),
                "date-time" => "Timestamp".to_owned(),
                "time" => "Time".to_owned(),
                "byte" | "binary" => "LargeBinary".to_owned(),
                _ => {
                    if let Some(ml) = schema.get("maxLength").and_then(Value::as_u64) {
                        format!("String({ml})")
                    } else {
                        "String".to_owned()
                    }
                }
            }
        }
        "integer" => match fmt {
            "int64" => "Integer64".to_owned(),
            _ => "Integer".to_owned(),
        },
        "number" => match fmt {
            "double" | "float" => "Double".to_owned(),
            _ => "Decimal(15,2)".to_owned(),
        },
        "boolean" => "Boolean".to_owned(),
        "array" => {
            if let Some(items) = schema.get("items") {
                if let Some(ref_str) = items.get("$ref").and_then(Value::as_str) {
                    let target = sanitize_ident(ref_str.rsplit('/').next().unwrap_or(ref_str));
                    return format!("Association to many {target}");
                }
                return format!("many {}", map_openapi_schema_to_cds(items));
            }
            "many String".to_owned()
        }
        "object" => "LargeString".to_owned(),
        _ => "String".to_owned(),
    }
}

// ---------------------------------------------------------------------------
// CDS Emitter
// ---------------------------------------------------------------------------

fn emit_cds_result(
    service_name: &str,
    entities: &[ImportedEntity],
    complex_types: &[ImportedEntity],
) -> CapImportResult {
    let mut out = String::new();
    out.push_str("// External service imported via `cds import` on SAP Business AI Platform\n");
    out.push_str(&format!("service {service_name} {{\n"));

    for ct in complex_types {
        out.push_str(&format!("  type {} {{\n", ct.name));
        for f in &ct.fields {
            out.push_str(&format!("    {} : {};\n", f.name, f.cds_type));
        }
        out.push_str("  }\n\n");
    }

    let mut entity_names = Vec::with_capacity(entities.len());
    for ent in entities {
        entity_names.push(ent.name.clone());
        out.push_str(&format!("  entity {} {{\n", ent.name));
        for f in &ent.fields {
            let key_prefix = if f.is_key { "key " } else { "" };
            let nn_suffix = if f.not_null { " not null" } else { "" };
            out.push_str(&format!(
                "    {key_prefix}{} : {}{nn_suffix};\n",
                f.name, f.cds_type
            ));
        }
        out.push_str("  }\n");
    }

    out.push_str("}\n");

    CapImportResult {
        ok: true,
        cds_file_name: format!("srv/external/{service_name}.cds"),
        cds_content: out,
        entities: entity_names,
        diagnostics: Vec::new(),
    }
}

fn derive_service_name(preferred: Option<&str>, file_name: &str) -> String {
    if let Some(raw) = preferred {
        let clean = sanitize_service_name(raw);
        if !clean.is_empty() {
            return clean;
        }
    }
    let base = file_name.rsplit('/').next().unwrap_or(file_name);
    let stem = base.split('.').next().unwrap_or(base);
    let clean = sanitize_service_name(stem);
    if clean.is_empty() {
        "ExternalService".to_owned()
    } else {
        clean
    }
}

fn sanitize_service_name(raw: &str) -> String {
    let mut out = String::new();
    let mut cap_next = true;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            if cap_next {
                out.push(ch.to_ascii_uppercase());
                cap_next = false;
            } else {
                out.push(ch);
            }
        } else if ch == '_' {
            out.push('_');
            cap_next = false;
        } else {
            cap_next = true;
        }
    }
    if out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out.insert(0, 'S');
    }
    out
}

fn sanitize_ident(raw: &str) -> String {
    let mut out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() {
        return "field".to_owned();
    }
    if out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

// ---------------------------------------------------------------------------
// Pure-Rust Lightweight XML Tag Scanner (shared pattern for EDMX & CalcView)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct XmlTag {
    pub name: String,
    pub attrs: BTreeMap<String, String>,
    pub is_closing: bool,
    pub is_self_closing: bool,
}

impl XmlTag {
    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.get(key).map(String::as_str).or_else(|| {
            self.attrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v.as_str())
        })
    }
}

pub(crate) fn xml_local_name(tag: &str) -> &str {
    tag.rsplit(':').next().unwrap_or(tag)
}

pub(crate) fn scan_xml_tags(src: &str) -> Vec<XmlTag> {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    let mut out = Vec::new();

    while i < n {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        i += 1;
        if i >= n {
            break;
        }
        // Skip comments `<!-- ... -->`
        if src[i..].starts_with("!--") {
            if let Some(end) = src[i + 3..].find("-->") {
                i = i + 3 + end + 3;
            } else {
                break;
            }
            continue;
        }
        // Skip XML declaration `<?...?>` or `<!DOCTYPE ...>`
        if bytes[i] == b'?' || bytes[i] == b'!' {
            if let Some(end) = src[i..].find('>') {
                i += end + 1;
            } else {
                break;
            }
            continue;
        }

        let is_closing = if bytes[i] == b'/' {
            i += 1;
            true
        } else {
            false
        };

        while i < n && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < n && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/' {
            i += 1;
        }
        let name = src[name_start..i].to_owned();
        let mut attrs = BTreeMap::new();
        let mut is_self_closing = false;

        while i < n {
            while i < n && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= n {
                break;
            }
            if bytes[i] == b'>' {
                i += 1;
                break;
            }
            if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'>') {
                is_self_closing = true;
                i += 2;
                break;
            }
            let kstart = i;
            while i < n
                && bytes[i] != b'='
                && !bytes[i].is_ascii_whitespace()
                && bytes[i] != b'>'
                && bytes[i] != b'/'
            {
                i += 1;
            }
            let key = src[kstart..i].to_owned();
            while i < n && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < n && bytes[i] == b'=' {
                i += 1;
                while i < n && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                if i < n && (bytes[i] == b'"' || bytes[i] == b'\'') {
                    let q = bytes[i];
                    i += 1;
                    let vstart = i;
                    while i < n && bytes[i] != q {
                        i += 1;
                    }
                    let val = unescape_xml(&src[vstart..i]);
                    if i < n {
                        i += 1;
                    }
                    if !key.is_empty() {
                        attrs.insert(key, val);
                    }
                } else {
                    let vstart = i;
                    while i < n
                        && !bytes[i].is_ascii_whitespace()
                        && bytes[i] != b'>'
                        && bytes[i] != b'/'
                    {
                        i += 1;
                    }
                    if !key.is_empty() {
                        attrs.insert(key, src[vstart..i].to_owned());
                    }
                }
            }
        }

        if !name.is_empty() {
            out.push(XmlTag {
                name,
                attrs,
                is_closing,
                is_self_closing,
            });
        }
    }

    out
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}
