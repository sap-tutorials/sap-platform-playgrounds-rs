//! Pure-Rust CAP CDS Lexer, Parser, CSN Compiler, SQLite/SAP HANA Cloud DDL
//! Generators, OData V4 EDMX `$metadata` Generator, and CAP 10 Clean-Core Linter.

use sap_playground_core::{
    DiagnosticSeverity, PlaygroundDiagnostic, QuickFix, TextEdit, WorkspaceFile,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// Data model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdsModel {
    pub namespaces: Vec<String>,
    pub entities: BTreeMap<String, CdsEntity>,
    pub aspects: BTreeMap<String, CdsAspect>,
    pub types: BTreeMap<String, CdsTypeDef>,
    pub services: BTreeMap<String, CdsService>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub events: BTreeMap<String, CdsEvent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CdsBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Concat,
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CdsUnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CdsExpr {
    Literal(Value),
    Path(Vec<String>),
    Binary {
        op: CdsBinOp,
        left: Box<CdsExpr>,
        right: Box<CdsExpr>,
    },
    Unary {
        op: CdsUnaryOp,
        expr: Box<CdsExpr>,
    },
    Case {
        whens: Vec<(CdsExpr, CdsExpr)>,
        else_expr: Option<Box<CdsExpr>>,
    },
    Aggregate {
        func: String,
        arg: Option<Box<CdsExpr>>,
    },
    Call {
        name: String,
        args: Vec<CdsExpr>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdsViewColumn {
    pub expr: CdsExpr,
    pub alias: String,
    #[serde(default)]
    pub is_key: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdsViewDef {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_alias: Option<String>,
    #[serde(default)]
    pub select_all: bool,
    #[serde(default)]
    pub columns: Vec<CdsViewColumn>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluding: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub where_expr: Option<CdsExpr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub group_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub having_expr: Option<CdsExpr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mixin_fields: Vec<CdsField>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdsEvent {
    pub name: String,
    pub fields: Vec<CdsField>,
    pub annotations: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdsEntity {
    pub name: String,
    pub short_name: String,
    pub namespace: Option<String>,
    pub aspects: Vec<String>,
    pub fields: Vec<CdsField>,
    pub annotations: BTreeMap<String, Value>,
    pub projection_on: Option<String>,
    pub actions: Vec<CdsAction>,
    pub source_file: String,
    #[serde(default)]
    pub is_view: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_def: Option<CdsViewDef>,
}

impl CdsEntity {
    pub fn is_external_persistence(&self) -> bool {
        annotation_truthy(&self.annotations, "cds.persistence.exists")
            || annotation_truthy(&self.annotations, "cds.persistence.calcview")
    }

    pub fn has_localized_fields(&self) -> bool {
        self.fields.iter().any(|f| f.is_localized)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdsField {
    pub name: String,
    pub is_key: bool,
    pub type_name: String,
    pub type_args: Vec<String>,
    pub default_value: Option<Value>,
    pub not_null: bool,
    pub is_many: bool,
    pub target: Option<String>,
    pub on_condition: Option<String>,
    pub annotations: BTreeMap<String, Value>,
    #[serde(default)]
    pub is_localized: bool,
    #[serde(default)]
    pub is_virtual: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirected_to: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub enum_values: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdsAspect {
    pub name: String,
    pub fields: Vec<CdsField>,
    pub annotations: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdsTypeDef {
    pub name: String,
    pub base_type: String,
    pub type_args: Vec<String>,
    pub fields: Vec<CdsField>,
    pub annotations: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub enum_values: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default)]
    pub is_many: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdsService {
    pub name: String,
    pub short_name: String,
    pub path: String,
    pub entities: Vec<CdsEntity>,
    pub actions: Vec<CdsAction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<CdsEvent>,
    pub annotations: BTreeMap<String, Value>,
    pub source_file: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActionKind {
    Action,
    Function,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdsAction {
    pub name: String,
    pub kind: ActionKind,
    pub params: Vec<CdsParam>,
    pub returns: Option<CdsReturnType>,
    pub annotations: BTreeMap<String, Value>,
    pub is_bound: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdsParam {
    pub name: String,
    pub type_name: String,
    pub type_args: Vec<String>,
    pub is_array: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CdsReturnType {
    pub is_array: bool,
    pub type_name: Option<String>,
    pub fields: Vec<CdsField>,
}

impl CdsField {
    pub fn is_association_or_composition(&self) -> bool {
        matches!(self.type_name.as_str(), "Association" | "Composition")
    }

    pub fn is_common_code_list(&self) -> bool {
        let short = self
            .type_name
            .rsplit('.')
            .next()
            .unwrap_or(&self.type_name);
        matches!(short, "Currency" | "Country" | "Language")
    }

    /// Resolve the navigation target entity name, including implicit targets for
    /// `@sap/cds/common` code-list types (`Country`, `Currency`, `Language`).
    pub fn effective_target(&self) -> Option<&str> {
        if let Some(r) = self.redirected_to.as_deref() {
            return Some(r);
        }
        if let Some(t) = self.target.as_deref() {
            return Some(t);
        }
        let short = self
            .type_name
            .rsplit('.')
            .next()
            .unwrap_or(&self.type_name);
        match short {
            "Country" => Some("sap.common.Countries"),
            "Currency" => Some("sap.common.Currencies"),
            "Language" => Some("sap.common.Languages"),
            _ => None,
        }
    }

    /// Column name materialized in SQL tables for single associations or common code lists.
    pub fn foreign_key_col(&self) -> Option<String> {
        if self.is_many {
            return None;
        }
        if self.is_common_code_list() {
            return Some(format!("{}_code", self.name));
        }
        if self.is_association_or_composition() {
            let target_short = self
                .target
                .as_deref()
                .map(|t| t.rsplit('.').next().unwrap_or(t))
                .unwrap_or("");
            if matches!(
                target_short,
                "Currencies" | "Countries" | "Languages" | "Currency" | "Country" | "Language"
            ) {
                return Some(format!("{}_code", self.name));
            }
            return Some(format!("{}_ID", self.name));
        }
        None
    }

    pub fn is_mandatory(&self) -> bool {
        self.not_null
            || annotation_truthy(&self.annotations, "mandatory")
            || annotation_truthy(&self.annotations, "assert.notNull")
    }
}

pub fn annotation_truthy(annotations: &BTreeMap<String, Value>, key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    annotations.iter().any(|(k, v)| {
        k.to_ascii_lowercase() == lower
            && match v {
                Value::Bool(b) => *b,
                Value::Null => false,
                Value::String(s) => !s.is_empty() && s != "false",
                _ => true,
            }
    })
}

pub fn annotation_get<'a>(
    annotations: &'a BTreeMap<String, Value>,
    key: &str,
) -> Option<&'a Value> {
    let lower = key.to_ascii_lowercase();
    annotations
        .iter()
        .find(|(k, _)| k.to_ascii_lowercase() == lower)
        .map(|(_, v)| v)
}

impl CdsModel {
    pub fn find_entity(&self, name: &str) -> Option<&CdsEntity> {
        if let Some(e) = self.entities.get(name) {
            return Some(e);
        }
        let lower = name.to_ascii_lowercase();
        if let Some(e) = self.entities.values().find(|e| {
            e.name.to_ascii_lowercase() == lower || e.short_name.to_ascii_lowercase() == lower
        }) {
            return Some(e);
        }
        for svc in self.services.values() {
            if let Some(e) = svc.entities.iter().find(|e| {
                e.name.to_ascii_lowercase() == lower || e.short_name.to_ascii_lowercase() == lower
            }) {
                return Some(e);
            }
        }
        None
    }

    pub fn find_service(&self, name: &str) -> Option<&CdsService> {
        if let Some(s) = self.services.get(name) {
            return Some(s);
        }
        let lower = name.to_ascii_lowercase();
        self.services.values().find(|s| {
            s.name.to_ascii_lowercase() == lower
                || s.short_name.to_ascii_lowercase() == lower
                || service_slug(&s.short_name) == lower
        })
    }

    pub fn find_type(&self, name: &str) -> Option<&CdsTypeDef> {
        if let Some(t) = self.types.get(name) {
            return Some(t);
        }
        let lower = name.to_ascii_lowercase();
        let short = name.rsplit('.').next().unwrap_or(name).to_ascii_lowercase();
        self.types.values().find(|t| {
            let tshort = t
                .name
                .rsplit('.')
                .next()
                .unwrap_or(&t.name)
                .to_ascii_lowercase();
            t.name.to_ascii_lowercase() == lower || tshort == short
        })
    }

    fn resolve_field_primitive_type<'a>(&'a self, field: &'a CdsField) -> (&'a str, &'a [String]) {
        if !is_primitive_cds_type(&field.type_name)
            && let Some(td) = self.find_type(&field.type_name)
            && !td.base_type.is_empty()
            && !matches!(td.base_type.as_str(), "Association" | "Composition")
        {
            return (&td.base_type, &td.type_args);
        }
        (&field.type_name, &field.type_args)
    }

    /// Generate CAP CSN v2-style JSON.
    pub fn to_csn_json(&self) -> Value {
        let mut defs = Map::new();

        for (name, td) in &self.types {
            let mut obj = Map::new();
            obj.insert("kind".into(), json!("type"));
            if !td.base_type.is_empty() {
                if matches!(td.base_type.as_str(), "Association" | "Composition") {
                    obj.insert("type".into(), json!(format!("cds.{}", td.base_type)));
                    if td.is_many {
                        obj.insert("cardinality".into(), json!({ "max": "*" }));
                    }
                    if let Some(tgt) = &td.target {
                        obj.insert("target".into(), json!(tgt));
                    }
                } else {
                    obj.insert("type".into(), json!(cds_type_name(&td.base_type)));
                }
            }
            if !td.enum_values.is_empty() {
                obj.insert("enum".into(), enum_map_to_csn(&td.enum_values));
            }
            if !td.fields.is_empty() {
                obj.insert("elements".into(), fields_to_csn(&td.fields));
            }
            insert_annotations(&mut obj, &td.annotations);
            defs.insert(name.clone(), Value::Object(obj));
        }

        for (name, asp) in &self.aspects {
            let mut obj = Map::new();
            obj.insert("kind".into(), json!("aspect"));
            obj.insert("elements".into(), fields_to_csn(&asp.fields));
            insert_annotations(&mut obj, &asp.annotations);
            defs.insert(name.clone(), Value::Object(obj));
        }

        for (name, ev) in &self.events {
            defs.insert(name.clone(), event_to_csn(ev));
        }

        for (name, ent) in &self.entities {
            defs.insert(name.clone(), entity_to_csn(ent));
            if !ent.is_view && ent.projection_on.is_none() && ent.has_localized_fields() {
                defs.insert(format!("{name}.texts"), localized_texts_entity_to_csn(ent));
            }
        }

        for (name, svc) in &self.services {
            let mut svc_obj = Map::new();
            svc_obj.insert("kind".into(), json!("service"));
            svc_obj.insert("@path".into(), json!(svc.path));
            insert_annotations(&mut svc_obj, &svc.annotations);
            if !svc.actions.is_empty() {
                svc_obj.insert("actions".into(), actions_to_csn(&svc.actions));
            }
            defs.insert(name.clone(), Value::Object(svc_obj));

            for ent in &svc.entities {
                let full_name = format!("{}.{}", svc.name, ent.short_name);
                defs.insert(full_name, entity_to_csn(ent));
            }
            for ev in &svc.events {
                let full_name = format!("{}.{}", svc.name, ev.name);
                defs.insert(full_name, event_to_csn(ev));
            }
        }

        json!({
            "csnInteropEffective": "1.0",
            "meta": {
                "creator": "sap-cap-playground (SAP Business AI Platform)"
            },
            "definitions": Value::Object(defs)
        })
    }

    /// Generate SQLite DDL statements for all concrete entities (plus `<Entity>_texts` for localized fields).
    pub fn to_sqlite_ddl(&self) -> String {
        let tables = self.concrete_entities();
        let mut out = Vec::new();
        for ent in tables {
            let table_name = sql_table_name(&ent.name);
            let mut col_defs = Vec::new();
            let mut pks = Vec::new();

            for field in &ent.fields {
                if field.is_many || field.is_virtual {
                    continue;
                }
                let (col_name, sql_type) = if let Some(fk) = field.foreign_key_col() {
                    let fk_type = if fk.ends_with("_code") {
                        "VARCHAR(3)".to_owned()
                    } else {
                        self.resolve_target_key_sqlite_type(field.target.as_deref())
                    };
                    (fk, fk_type)
                } else {
                    let (tname, targs) = self.resolve_field_primitive_type(field);
                    (field.name.clone(), sqlite_type(tname, targs))
                };

                let mut def = format!("  {col_name} {sql_type}");
                if field.is_key || field.not_null {
                    def.push_str(" NOT NULL");
                }
                if let Some(dv) = &field.default_value {
                    def.push_str(&format!(" DEFAULT {}", sql_literal(dv)));
                }
                if field.is_key {
                    pks.push(col_name);
                }
                col_defs.push(def);
            }

            if !pks.is_empty() {
                col_defs.push(format!("  PRIMARY KEY ({})", pks.join(", ")));
            }

            out.push(format!(
                "CREATE TABLE {table_name} (\n{}\n);",
                col_defs.join(",\n")
            ));

            if ent.has_localized_fields() {
                let texts_table = format!("{table_name}_texts");
                let mut tcols = vec!["  locale VARCHAR(14) NOT NULL".to_owned()];
                let mut tpks = vec!["locale".to_owned()];
                for field in &ent.fields {
                    if field.is_key && !field.is_many && !field.is_virtual {
                        let col = field
                            .foreign_key_col()
                            .unwrap_or_else(|| field.name.clone());
                        let (tname, targs) = self.resolve_field_primitive_type(field);
                        let st = sqlite_type(tname, targs);
                        tcols.push(format!("  {col} {st} NOT NULL"));
                        tpks.push(col);
                    }
                }
                for field in &ent.fields {
                    if field.is_localized && !field.is_virtual {
                        let (tname, targs) = self.resolve_field_primitive_type(field);
                        let st = sqlite_type(tname, targs);
                        tcols.push(format!("  {} {st}", field.name));
                    }
                }
                tcols.push(format!("  PRIMARY KEY ({})", tpks.join(", ")));
                out.push(format!(
                    "CREATE TABLE {texts_table} (\n{}\n);",
                    tcols.join(",\n")
                ));
            }
        }
        out.join("\n\n")
    }

    /// Generate SAP HANA Cloud DDL statements for all concrete entities (plus `<ENTITY>_TEXTS` for localized fields).
    pub fn to_hana_ddl(&self) -> String {
        let tables = self.concrete_entities();
        let mut out = Vec::new();
        for ent in tables {
            let table_name = sql_table_name(&ent.name).to_ascii_uppercase();
            let mut col_defs = Vec::new();
            let mut pks = Vec::new();

            for field in &ent.fields {
                if field.is_many || field.is_virtual {
                    continue;
                }
                let (col_name, sql_type) = if let Some(fk) = field.foreign_key_col() {
                    let fk_type = if fk.ends_with("_code") {
                        "NVARCHAR(3)".to_owned()
                    } else {
                        self.resolve_target_key_hana_type(field.target.as_deref())
                    };
                    (fk, fk_type)
                } else {
                    let (tname, targs) = self.resolve_field_primitive_type(field);
                    (field.name.clone(), hana_type(tname, targs))
                };

                let col_ident = format!("\"{}\"", col_name.to_ascii_uppercase());
                let mut def = format!("  {col_ident} {sql_type}");
                if field.is_key || field.not_null {
                    def.push_str(" NOT NULL");
                }
                if let Some(dv) = &field.default_value {
                    def.push_str(&format!(" DEFAULT {}", sql_literal(dv)));
                }
                if field.is_key {
                    pks.push(col_ident);
                }
                col_defs.push(def);
            }

            if !pks.is_empty() {
                col_defs.push(format!("  PRIMARY KEY ({})", pks.join(", ")));
            }

            out.push(format!(
                "CREATE COLUMN TABLE \"{table_name}\" (\n{}\n);",
                col_defs.join(",\n")
            ));

            if ent.has_localized_fields() {
                let texts_table = format!("{table_name}_TEXTS");
                let mut tcols = vec!["  \"LOCALE\" NVARCHAR(14) NOT NULL".to_owned()];
                let mut tpks = vec!["\"LOCALE\"".to_owned()];
                for field in &ent.fields {
                    if field.is_key && !field.is_many && !field.is_virtual {
                        let col = field
                            .foreign_key_col()
                            .unwrap_or_else(|| field.name.clone());
                        let (tname, targs) = self.resolve_field_primitive_type(field);
                        let st = hana_type(tname, targs);
                        let ident = format!("\"{}\"", col.to_ascii_uppercase());
                        tcols.push(format!("  {ident} {st} NOT NULL"));
                        tpks.push(ident);
                    }
                }
                for field in &ent.fields {
                    if field.is_localized && !field.is_virtual {
                        let (tname, targs) = self.resolve_field_primitive_type(field);
                        let st = hana_type(tname, targs);
                        let ident = format!("\"{}\"", field.name.to_ascii_uppercase());
                        tcols.push(format!("  {ident} {st}"));
                    }
                }
                tcols.push(format!("  PRIMARY KEY ({})", tpks.join(", ")));
                out.push(format!(
                    "CREATE COLUMN TABLE \"{texts_table}\" (\n{}\n);",
                    tcols.join(",\n")
                ));
            }
        }
        out.join("\n\n")
    }

    /// Generate OData V4 CSDL XML (`$metadata`) for the given service name.
    pub fn to_odata_edmx(&self, service_name: &str) -> String {
        let Some(svc) = self.find_service(service_name) else {
            return format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
                 <edmx:Edmx Version=\"4.0\" xmlns:edmx=\"http://docs.oasis-open.org/odata/ns/edmx\">\n\
                   <edmx:DataServices>\n\
                     <Schema Namespace=\"{}\" xmlns=\"http://docs.oasis-open.org/odata/ns/edm\">\n\
                       <EntityContainer Name=\"EntityContainer\"/>\n\
                     </Schema>\n\
                   </edmx:DataServices>\n\
                 </edmx:Edmx>",
                xml_escape(service_name)
            );
        };

        let ns = xml_escape(&svc.name);
        let mut xml = String::new();
        xml.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
        xml.push_str(
            "<edmx:Edmx Version=\"4.0\" xmlns:edmx=\"http://docs.oasis-open.org/odata/ns/edmx\">\n",
        );
        xml.push_str("  <edmx:DataServices>\n");
        xml.push_str(&format!(
            "    <Schema Namespace=\"{ns}\" xmlns=\"http://docs.oasis-open.org/odata/ns/edm\">\n"
        ));

        // EntityContainer
        xml.push_str("      <EntityContainer Name=\"EntityContainer\">\n");
        for ent in &svc.entities {
            let ename = xml_escape(&ent.short_name);
            xml.push_str(&format!(
                "        <EntitySet Name=\"{ename}\" EntityType=\"{ns}.{ename}\"/>\n"
            ));
        }
        for act in &svc.actions {
            let aname = xml_escape(&act.name);
            match act.kind {
                ActionKind::Action => {
                    xml.push_str(&format!(
                        "        <ActionImport Name=\"{aname}\" Action=\"{ns}.{aname}\"/>\n"
                    ));
                }
                ActionKind::Function => {
                    xml.push_str(&format!(
                        "        <FunctionImport Name=\"{aname}\" Function=\"{ns}.{aname}\"/>\n"
                    ));
                }
            }
        }
        xml.push_str("      </EntityContainer>\n");

        // EntityTypes
        let mut extra_complex_types: Vec<(String, Vec<CdsField>)> = Vec::new();
        for ent in &svc.entities {
            let ename = xml_escape(&ent.short_name);
            xml.push_str(&format!("      <EntityType Name=\"{ename}\">\n"));

            let keys: Vec<&CdsField> = ent.fields.iter().filter(|f| f.is_key).collect();
            if !keys.is_empty() {
                xml.push_str("        <Key>\n");
                for k in keys {
                    let kname = k.foreign_key_col().unwrap_or_else(|| k.name.clone());
                    xml.push_str(&format!(
                        "          <PropertyRef Name=\"{}\"/>\n",
                        xml_escape(&kname)
                    ));
                }
                xml.push_str("        </Key>\n");
            }

            for field in &ent.fields {
                if field.is_association_or_composition() {
                    let effective_target =
                        field.redirected_to.as_deref().or(field.target.as_deref());
                    let target_short = effective_target
                        .map(|t| t.rsplit('.').next().unwrap_or(t))
                        .unwrap_or("Entity");
                    let nav_type = if field.is_many {
                        format!("Collection({ns}.{})", xml_escape(target_short))
                    } else {
                        format!("{ns}.{}", xml_escape(target_short))
                    };
                    xml.push_str(&format!(
                        "        <NavigationProperty Name=\"{}\" Type=\"{nav_type}\"/>\n",
                        xml_escape(&field.name)
                    ));
                    if let Some(fk) = field.foreign_key_col() {
                        let fk_edm = if fk.ends_with("_code") {
                            "Edm.String".to_owned()
                        } else {
                            self.resolve_target_key_edm_type(effective_target)
                        };
                        xml.push_str(&format!(
                            "        <Property Name=\"{}\" Type=\"{fk_edm}\"/>\n",
                            xml_escape(&fk)
                        ));
                    }
                } else if field.is_common_code_list() {
                    let fk = field
                        .foreign_key_col()
                        .unwrap_or_else(|| format!("{}_code", field.name));
                    xml.push_str(&format!(
                        "        <Property Name=\"{}\" Type=\"Edm.String\" MaxLength=\"3\"/>\n",
                        xml_escape(&fk)
                    ));
                } else {
                    let (tname, targs) = self.resolve_field_primitive_type(field);
                    let edm = edm_type(tname);
                    let mut attrs = format!("Name=\"{}\" Type=\"{edm}\"", xml_escape(&field.name));
                    if field.is_key || field.is_mandatory() {
                        attrs.push_str(" Nullable=\"false\"");
                    }
                    if tname.eq_ignore_ascii_case("String")
                        && let Some(len) = targs.first()
                    {
                        attrs.push_str(&format!(" MaxLength=\"{}\"", xml_escape(len)));
                    }
                    if tname.eq_ignore_ascii_case("Decimal") {
                        if let Some(p) = targs.first() {
                            attrs.push_str(&format!(" Precision=\"{}\"", xml_escape(p)));
                        }
                        if let Some(s) = targs.get(1) {
                            attrs.push_str(&format!(" Scale=\"{}\"", xml_escape(s)));
                        }
                    }
                    xml.push_str(&format!("        <Property {attrs}/>\n"));
                }
            }
            xml.push_str("      </EntityType>\n");

            // Bound actions/functions on entity
            for act in &ent.actions {
                write_action_edmx(
                    &mut xml,
                    act,
                    &ns,
                    Some(&ent.short_name),
                    &mut extra_complex_types,
                );
            }
        }

        // Unbound actions/functions on service
        for act in &svc.actions {
            write_action_edmx(&mut xml, act, &ns, None, &mut extra_complex_types);
        }

        // Inline ComplexTypes for structured return types
        for (cname, fields) in extra_complex_types {
            xml.push_str(&format!(
                "      <ComplexType Name=\"{}\">\n",
                xml_escape(&cname)
            ));
            for f in fields {
                xml.push_str(&format!(
                    "        <Property Name=\"{}\" Type=\"{}\"/>\n",
                    xml_escape(&f.name),
                    edm_type(&f.type_name)
                ));
            }
            xml.push_str("      </ComplexType>\n");
        }

        xml.push_str("    </Schema>\n");
        xml.push_str("  </edmx:DataServices>\n");
        xml.push_str("</edmx:Edmx>\n");
        xml
    }

    /// Collect all non-builtin custom role names referenced in `@requires` and `@restrict` (`to`)
    /// annotations across services, entities, and actions.
    pub fn collect_custom_roles(&self) -> Vec<String> {
        let mut seen_lower = std::collections::BTreeSet::new();
        let mut roles = Vec::new();
        let mut collect_from = |anns: &BTreeMap<String, Value>| {
            if let Some(req) = annotation_get(anns, "requires") {
                push_custom_roles_from_value(req, &mut seen_lower, &mut roles);
            }
            if let Some(rest) = annotation_get(anns, "restrict") {
                let rules: Vec<&Value> = match rest {
                    Value::Array(arr) => arr.iter().collect(),
                    Value::Object(_) => vec![rest],
                    _ => Vec::new(),
                };
                for rule in rules {
                    if let Some(to_val) = rule.get("to") {
                        push_custom_roles_from_value(to_val, &mut seen_lower, &mut roles);
                    }
                }
            }
        };

        for ent in self.entities.values() {
            collect_from(&ent.annotations);
            for act in &ent.actions {
                collect_from(&act.annotations);
            }
        }
        for svc in self.services.values() {
            collect_from(&svc.annotations);
            for ent in &svc.entities {
                collect_from(&ent.annotations);
                for act in &ent.actions {
                    collect_from(&act.annotations);
                }
            }
            for act in &svc.actions {
                collect_from(&act.annotations);
            }
        }
        roles.sort_by_key(|a| a.to_ascii_lowercase());
        roles
    }

    /// Compile CDS `@requires` / `@restrict` role references into an SAP XSUAA `xs-security.json`
    /// descriptor (`cds compile --to xsuaa`).
    pub fn to_xsuaa_json(&self, app_name: &str) -> String {
        let clean_app = app_name.trim();
        let xsappname = if clean_app.is_empty() {
            "cap-app"
        } else {
            clean_app
        };
        let roles = self.collect_custom_roles();
        let scopes: Vec<Value> = roles
            .iter()
            .map(|r| {
                json!({
                    "name": format!("$XSAPPNAME.{r}"),
                    "description": r,
                })
            })
            .collect();
        let role_templates: Vec<Value> = roles
            .iter()
            .map(|r| {
                json!({
                    "name": r,
                    "description": "generated",
                    "scope-references": [format!("$XSAPPNAME.{r}")],
                    "attribute-references": [],
                })
            })
            .collect();
        let doc = json!({
            "xsappname": xsappname,
            "tenant-mode": "dedicated",
            "scopes": scopes,
            "attributes": [],
            "role-templates": role_templates,
        });
        serde_json::to_string_pretty(&doc).unwrap_or_else(|_| doc.to_string())
    }

    fn concrete_entities(&self) -> Vec<&CdsEntity> {
        let mut list: Vec<&CdsEntity> = self
            .entities
            .values()
            .filter(|e| e.projection_on.is_none() && !e.is_view && !e.is_external_persistence())
            .collect();
        if list.is_empty() {
            for svc in self.services.values() {
                for ent in &svc.entities {
                    if !ent.is_view && !ent.is_external_persistence() {
                        list.push(ent);
                    }
                }
            }
        }
        list
    }

    fn resolve_target_key_field(&self, target: Option<&str>) -> Option<&CdsField> {
        let target_name = target?;
        let ent = self.find_entity(target_name)?;
        ent.fields.iter().find(|f| f.is_key)
    }

    fn resolve_target_key_sqlite_type(&self, target: Option<&str>) -> String {
        if let Some(k) = self.resolve_target_key_field(target) {
            sqlite_type(&k.type_name, &k.type_args)
        } else {
            "INTEGER".to_owned()
        }
    }

    fn resolve_target_key_hana_type(&self, target: Option<&str>) -> String {
        if let Some(k) = self.resolve_target_key_field(target) {
            hana_type(&k.type_name, &k.type_args)
        } else {
            "INTEGER".to_owned()
        }
    }

    fn resolve_target_key_edm_type(&self, target: Option<&str>) -> String {
        if let Some(k) = self.resolve_target_key_field(target) {
            edm_type(&k.type_name).to_owned()
        } else {
            "Edm.Int32".to_owned()
        }
    }
}

fn write_action_edmx(
    xml: &mut String,
    act: &CdsAction,
    ns: &str,
    bound_entity: Option<&str>,
    complex_types: &mut Vec<(String, Vec<CdsField>)>,
) {
    let tag = match act.kind {
        ActionKind::Action => "Action",
        ActionKind::Function => "Function",
    };
    let is_bound = bound_entity.is_some() || act.is_bound;
    xml.push_str(&format!(
        "      <{tag} Name=\"{}\" IsBound=\"{}\">\n",
        xml_escape(&act.name),
        if is_bound { "true" } else { "false" }
    ));
    if let Some(ent_name) = bound_entity {
        xml.push_str(&format!(
            "        <Parameter Name=\"in\" Type=\"{ns}.{}\"/>\n",
            xml_escape(ent_name)
        ));
    }
    for p in &act.params {
        let base = if is_primitive_cds_type(&p.type_name) {
            edm_type(&p.type_name).to_owned()
        } else {
            format!(
                "{ns}.{}",
                xml_escape(p.type_name.rsplit('.').next().unwrap_or(&p.type_name))
            )
        };
        let ptype = if p.is_array {
            format!("Collection({base})")
        } else {
            base
        };
        xml.push_str(&format!(
            "        <Parameter Name=\"{}\" Type=\"{ptype}\"/>\n",
            xml_escape(&p.name)
        ));
    }
    if let Some(ret) = &act.returns {
        let rtype = if !ret.fields.is_empty() {
            let cname = format!("return_{}", act.name);
            complex_types.push((cname.clone(), ret.fields.clone()));
            if ret.is_array {
                format!("Collection({ns}.{})", xml_escape(&cname))
            } else {
                format!("{ns}.{}", xml_escape(&cname))
            }
        } else if let Some(t) = &ret.type_name {
            let base = if is_primitive_cds_type(t) {
                edm_type(t).to_owned()
            } else {
                format!("{ns}.{}", xml_escape(t.rsplit('.').next().unwrap_or(t)))
            };
            if ret.is_array {
                format!("Collection({base})")
            } else {
                base
            }
        } else {
            "Edm.String".to_owned()
        };
        xml.push_str(&format!("        <ReturnType Type=\"{rtype}\"/>\n"));
    }
    xml.push_str(&format!("      </{tag}>\n"));
}

fn entity_to_csn(ent: &CdsEntity) -> Value {
    let mut obj = Map::new();
    obj.insert("kind".into(), json!("entity"));
    if let Some(proj) = &ent.projection_on {
        obj.insert("projection".into(), json!({ "from": { "ref": [proj] } }));
    }
    if let Some(vd) = &ent.view_def {
        obj.insert(
            "query".into(),
            json!({
                "SELECT": {
                    "from": { "ref": [vd.source] },
                    "columns": vd.columns.iter().map(|c| c.alias.clone()).collect::<Vec<_>>(),
                    "groupBy": vd.group_by
                }
            }),
        );
    }
    obj.insert("elements".into(), fields_to_csn(&ent.fields));
    if !ent.actions.is_empty() {
        obj.insert("actions".into(), actions_to_csn(&ent.actions));
    }
    insert_annotations(&mut obj, &ent.annotations);
    Value::Object(obj)
}

fn event_to_csn(ev: &CdsEvent) -> Value {
    let mut obj = Map::new();
    obj.insert("kind".into(), json!("event"));
    obj.insert("elements".into(), fields_to_csn(&ev.fields));
    insert_annotations(&mut obj, &ev.annotations);
    Value::Object(obj)
}

fn localized_texts_entity_to_csn(ent: &CdsEntity) -> Value {
    let mut fields = vec![CdsField {
        name: "locale".to_owned(),
        is_key: true,
        type_name: "String".to_owned(),
        type_args: vec!["14".to_owned()],
        not_null: true,
        ..CdsField::default()
    }];
    for f in &ent.fields {
        if f.is_key && !f.is_many && !f.is_virtual {
            fields.push(f.clone());
        }
    }
    for f in &ent.fields {
        if f.is_localized && !f.is_virtual {
            let mut copy = f.clone();
            copy.is_localized = false;
            fields.push(copy);
        }
    }
    let mut obj = Map::new();
    obj.insert("kind".into(), json!("entity"));
    obj.insert("elements".into(), fields_to_csn(&fields));
    Value::Object(obj)
}

fn enum_map_to_csn(enum_values: &BTreeMap<String, Value>) -> Value {
    let mut map = Map::new();
    for (k, v) in enum_values {
        map.insert(k.clone(), json!({ "val": v }));
    }
    Value::Object(map)
}

fn fields_to_csn(fields: &[CdsField]) -> Value {
    let mut elems = Map::new();
    for f in fields {
        let mut fo = Map::new();
        if f.is_key {
            fo.insert("key".into(), json!(true));
        }
        if f.is_virtual {
            fo.insert("virtual".into(), json!(true));
        }
        if f.is_localized {
            fo.insert("localized".into(), json!(true));
        }
        if f.is_association_or_composition() {
            fo.insert("type".into(), json!(format!("cds.{}", f.type_name)));
            if f.is_many {
                fo.insert("cardinality".into(), json!({ "max": "*" }));
            }
            if let Some(t) = f.redirected_to.as_ref().or(f.target.as_ref()) {
                fo.insert("target".into(), json!(t));
            }
            if let Some(on) = &f.on_condition {
                fo.insert("on".into(), json!(on));
            }
        } else {
            fo.insert("type".into(), json!(cds_type_name(&f.type_name)));
            if f.type_name.eq_ignore_ascii_case("String")
                && let Some(len) = f.type_args.first().and_then(|s| s.parse::<u64>().ok())
            {
                fo.insert("length".into(), json!(len));
            }
            if f.type_name.eq_ignore_ascii_case("Vector")
                && let Some(dim) = f.type_args.first().and_then(|s| s.parse::<u64>().ok())
            {
                fo.insert("dimensions".into(), json!(dim));
            }
            if f.type_name.eq_ignore_ascii_case("Decimal") {
                if let Some(p) = f.type_args.first().and_then(|s| s.parse::<u64>().ok()) {
                    fo.insert("precision".into(), json!(p));
                }
                if let Some(s) = f.type_args.get(1).and_then(|s| s.parse::<u64>().ok()) {
                    fo.insert("scale".into(), json!(s));
                }
            }
        }
        if !f.enum_values.is_empty() {
            fo.insert("enum".into(), enum_map_to_csn(&f.enum_values));
        }
        if f.not_null {
            fo.insert("notNull".into(), json!(true));
        }
        if let Some(dv) = &f.default_value {
            fo.insert("default".into(), json!({ "val": dv }));
        }
        insert_annotations(&mut fo, &f.annotations);
        elems.insert(f.name.clone(), Value::Object(fo));
    }
    Value::Object(elems)
}

fn actions_to_csn(actions: &[CdsAction]) -> Value {
    let mut map = Map::new();
    for act in actions {
        let mut ao = Map::new();
        ao.insert(
            "kind".into(),
            json!(match act.kind {
                ActionKind::Action => "action",
                ActionKind::Function => "function",
            }),
        );
        if !act.params.is_empty() {
            let mut params = Map::new();
            for p in &act.params {
                let mut po = Map::new();
                po.insert("type".into(), json!(cds_type_name(&p.type_name)));
                if p.is_array {
                    po.insert(
                        "items".into(),
                        json!({ "type": cds_type_name(&p.type_name) }),
                    );
                }
                params.insert(p.name.clone(), Value::Object(po));
            }
            ao.insert("params".into(), Value::Object(params));
        }
        if let Some(ret) = &act.returns {
            let mut ro = Map::new();
            if !ret.fields.is_empty() {
                ro.insert("elements".into(), fields_to_csn(&ret.fields));
            } else if let Some(t) = &ret.type_name {
                if ret.is_array {
                    ro.insert("items".into(), json!({ "type": cds_type_name(t) }));
                } else {
                    ro.insert("type".into(), json!(cds_type_name(t)));
                }
            }
            ao.insert("returns".into(), Value::Object(ro));
        }
        insert_annotations(&mut ao, &act.annotations);
        map.insert(act.name.clone(), Value::Object(ao));
    }
    Value::Object(map)
}

fn insert_annotations(obj: &mut Map<String, Value>, annotations: &BTreeMap<String, Value>) {
    for (k, v) in annotations {
        let key = if k.starts_with('@') {
            k.clone()
        } else {
            format!("@{k}")
        };
        obj.insert(key, v.clone());
    }
}

fn cds_type_name(t: &str) -> String {
    if is_primitive_cds_type(t) {
        format!("cds.{t}")
    } else {
        t.to_owned()
    }
}

fn is_primitive_cds_type(t: &str) -> bool {
    matches!(
        t.to_ascii_lowercase().as_str(),
        "integer"
            | "integer64"
            | "int16"
            | "uint8"
            | "decimal"
            | "double"
            | "boolean"
            | "string"
            | "largestring"
            | "uuid"
            | "date"
            | "time"
            | "datetime"
            | "timestamp"
            | "binary"
            | "largebinary"
            | "vector"
    )
}

fn sqlite_type(t: &str, args: &[String]) -> String {
    match t.to_ascii_lowercase().as_str() {
        "integer" | "int16" | "uint8" | "integer64" => "INTEGER".to_owned(),
        "decimal" => {
            if args.len() >= 2 {
                format!("DECIMAL({},{})", args[0], args[1])
            } else if let Some(p) = args.first() {
                format!("DECIMAL({p})")
            } else {
                "DECIMAL(15,2)".to_owned()
            }
        }
        "double" => "REAL".to_owned(),
        "boolean" => "BOOLEAN".to_owned(),
        "uuid" => "VARCHAR(36)".to_owned(),
        "string" => {
            if let Some(len) = args.first() {
                format!("VARCHAR({len})")
            } else {
                "VARCHAR(255)".to_owned()
            }
        }
        "largestring" | "vector" => "TEXT".to_owned(),
        "timestamp" | "datetime" => "TIMESTAMP".to_owned(),
        "date" => "DATE".to_owned(),
        "time" => "TIME".to_owned(),
        "binary" | "largebinary" => "BLOB".to_owned(),
        _ => "TEXT".to_owned(),
    }
}

fn hana_type(t: &str, args: &[String]) -> String {
    match t.to_ascii_lowercase().as_str() {
        "integer" | "int16" | "uint8" => "INTEGER".to_owned(),
        "integer64" => "BIGINT".to_owned(),
        "decimal" => {
            if args.len() >= 2 {
                format!("DECIMAL({},{})", args[0], args[1])
            } else if let Some(p) = args.first() {
                format!("DECIMAL({p})")
            } else {
                "DECIMAL(15,2)".to_owned()
            }
        }
        "double" => "DOUBLE".to_owned(),
        "boolean" => "BOOLEAN".to_owned(),
        "uuid" => "NVARCHAR(36)".to_owned(),
        "string" => {
            if let Some(len) = args.first() {
                format!("NVARCHAR({len})")
            } else {
                "NVARCHAR(5000)".to_owned()
            }
        }
        "largestring" => "NCLOB".to_owned(),
        "vector" => {
            if let Some(dim) = args.first() {
                format!("REAL_VECTOR({dim})")
            } else {
                "REAL_VECTOR".to_owned()
            }
        }
        "timestamp" | "datetime" => "TIMESTAMP".to_owned(),
        "date" => "DATE".to_owned(),
        "time" => "TIME".to_owned(),
        "binary" | "largebinary" => "VARBINARY(5000)".to_owned(),
        _ => "NVARCHAR(5000)".to_owned(),
    }
}

fn edm_type(t: &str) -> &'static str {
    match t.to_ascii_lowercase().as_str() {
        "integer" => "Edm.Int32",
        "integer64" => "Edm.Int64",
        "int16" => "Edm.Int16",
        "uint8" => "Edm.Byte",
        "decimal" => "Edm.Decimal",
        "double" => "Edm.Double",
        "boolean" => "Edm.Boolean",
        "uuid" => "Edm.Guid",
        "date" => "Edm.Date",
        "time" => "Edm.TimeOfDay",
        "datetime" | "timestamp" => "Edm.DateTimeOffset",
        "binary" | "largebinary" => "Edm.Binary",
        _ => "Edm.String",
    }
}

fn sql_table_name(qualified: &str) -> String {
    qualified.replace('.', "_")
}

fn sql_literal(val: &Value) -> String {
    match val {
        Value::Null => "NULL".to_owned(),
        Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.to_owned(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => format!("'{}'", s.replace('\'', "''")),
        _ => format!("'{}'", val.to_string().replace('\'', "''")),
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn service_slug(name: &str) -> String {
    let short = name.rsplit('.').next().unwrap_or(name);
    let lower = short.to_ascii_lowercase();
    let trimmed = lower
        .strip_suffix("service")
        .filter(|s| !s.is_empty())
        .unwrap_or(&lower);
    trimmed.trim_end_matches(['-', '_']).to_owned()
}

// ---------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum TokenKind {
    Ident(String),
    String(String),
    Number(String),
    At,
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Colon,
    Semi,
    Comma,
    Dot,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    PipePipe,
    Hash,
    Eof,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    line: usize,
    col: usize,
}

struct Lexer<'a> {
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek2(&self) -> Option<u8> {
        self.bytes.get(self.pos + 1).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = self.bytes.get(self.pos).copied()?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(b)
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while let Some(b) = self.peek() {
                if b.is_ascii_whitespace() {
                    self.advance();
                } else {
                    break;
                }
            }
            if self.peek() == Some(b'/') && self.peek2() == Some(b'/') {
                while let Some(b) = self.advance() {
                    if b == b'\n' {
                        break;
                    }
                }
                continue;
            }
            if self.peek() == Some(b'/') && self.peek2() == Some(b'*') {
                self.advance();
                self.advance();
                while let Some(b) = self.advance() {
                    if b == b'*' && self.peek() == Some(b'/') {
                        self.advance();
                        break;
                    }
                }
                continue;
            }
            if self.peek() == Some(b'-') && self.peek2() == Some(b'-') {
                while let Some(b) = self.advance() {
                    if b == b'\n' {
                        break;
                    }
                }
                continue;
            }
            break;
        }
    }

    fn tokenize(mut self) -> Vec<Token> {
        let mut tokens = Vec::new();
        loop {
            self.skip_ws_and_comments();
            let line = self.line;
            let col = self.col;
            let Some(b) = self.peek() else {
                tokens.push(Token {
                    kind: TokenKind::Eof,
                    line,
                    col,
                });
                break;
            };

            let kind = match b {
                b'@' => {
                    self.advance();
                    TokenKind::At
                }
                b'{' => {
                    self.advance();
                    TokenKind::LBrace
                }
                b'}' => {
                    self.advance();
                    TokenKind::RBrace
                }
                b'(' => {
                    self.advance();
                    TokenKind::LParen
                }
                b')' => {
                    self.advance();
                    TokenKind::RParen
                }
                b'[' => {
                    self.advance();
                    TokenKind::LBracket
                }
                b']' => {
                    self.advance();
                    TokenKind::RBracket
                }
                b':' => {
                    self.advance();
                    TokenKind::Colon
                }
                b';' => {
                    self.advance();
                    TokenKind::Semi
                }
                b',' => {
                    self.advance();
                    TokenKind::Comma
                }
                b'.' => {
                    self.advance();
                    TokenKind::Dot
                }
                b'=' => {
                    self.advance();
                    if self.peek() == Some(b'=') {
                        self.advance();
                    }
                    TokenKind::Eq
                }
                b'!' if self.peek2() == Some(b'=') => {
                    self.advance();
                    self.advance();
                    TokenKind::Ne
                }
                b'<' => {
                    self.advance();
                    if self.peek() == Some(b'=') {
                        self.advance();
                        TokenKind::Le
                    } else if self.peek() == Some(b'>') {
                        self.advance();
                        TokenKind::Ne
                    } else {
                        TokenKind::Lt
                    }
                }
                b'>' => {
                    self.advance();
                    if self.peek() == Some(b'=') {
                        self.advance();
                        TokenKind::Ge
                    } else {
                        TokenKind::Gt
                    }
                }
                b'+' => {
                    self.advance();
                    TokenKind::Plus
                }
                b'-' => {
                    self.advance();
                    TokenKind::Minus
                }
                b'*' => {
                    self.advance();
                    TokenKind::Star
                }
                b'/' => {
                    self.advance();
                    TokenKind::Slash
                }
                b'%' => {
                    self.advance();
                    TokenKind::Percent
                }
                b'|' if self.peek2() == Some(b'|') => {
                    self.advance();
                    self.advance();
                    TokenKind::PipePipe
                }
                b'#' => {
                    self.advance();
                    TokenKind::Hash
                }
                b'\'' | b'"' | b'`' => {
                    let quote = b;
                    self.advance();
                    let mut s = String::new();
                    while let Some(ch) = self.advance() {
                        if ch == quote {
                            if self.peek() == Some(quote) {
                                self.advance();
                                s.push(quote as char);
                            } else {
                                break;
                            }
                        } else if ch == b'\\' {
                            if let Some(esc) = self.advance() {
                                match esc {
                                    b'n' => s.push('\n'),
                                    b't' => s.push('\t'),
                                    b'r' => s.push('\r'),
                                    other => s.push(other as char),
                                }
                            }
                        } else {
                            s.push(ch as char);
                        }
                    }
                    TokenKind::String(s)
                }
                c if c.is_ascii_digit() => {
                    let mut num = String::new();
                    while let Some(d) = self.peek() {
                        if d.is_ascii_digit() || d == b'.' {
                            num.push(self.advance().unwrap() as char);
                        } else {
                            break;
                        }
                    }
                    TokenKind::Number(num)
                }
                c if c.is_ascii_alphabetic() || c == b'_' || c == b'$' => {
                    let mut id = String::new();
                    while let Some(ch) = self.peek() {
                        if ch.is_ascii_alphanumeric() || ch == b'_' || ch == b'$' {
                            id.push(self.advance().unwrap() as char);
                        } else {
                            break;
                        }
                    }
                    TokenKind::Ident(id)
                }
                _ => {
                    // Skip unrecognized punctuation gracefully so annotations/expressions don't fail
                    self.advance();
                    continue;
                }
            };
            tokens.push(Token { kind, line, col });
        }
        tokens
    }
}

// ---------------------------------------------------------------------------
// Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PendingExtend {
    target: String,
    fields: Vec<CdsField>,
    annotations: BTreeMap<String, Value>,
}

#[derive(Debug, Clone)]
struct PendingAnnotate {
    target: String,
    annotations: BTreeMap<String, Value>,
    field_annotations: BTreeMap<String, BTreeMap<String, Value>>,
}

struct FileParser {
    file_name: String,
    tokens: Vec<Token>,
    pos: usize,
    namespace: Option<String>,
    aliases: BTreeMap<String, String>,
    diagnostics: Vec<PlaygroundDiagnostic>,
}

impl FileParser {
    fn new(file_name: &str, src: &str) -> Self {
        Self {
            file_name: file_name.to_owned(),
            tokens: Lexer::new(src).tokenize(),
            pos: 0,
            namespace: None,
            aliases: BTreeMap::new(),
            diagnostics: Vec::new(),
        }
    }

    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().unwrap())
    }

    fn peek_kind(&self) -> &TokenKind {
        &self.peek().kind
    }

    fn peek_n_kind(&self, n: usize) -> Option<&TokenKind> {
        self.tokens.get(self.pos + n).map(|t| &t.kind)
    }

    fn is_field_modifier(&self, kw: &str) -> bool {
        if !self.check_ident(kw) {
            return false;
        }
        match self.peek_n_kind(1) {
            Some(
                TokenKind::Colon
                | TokenKind::Semi
                | TokenKind::Comma
                | TokenKind::RBrace
                | TokenKind::LBrace
                | TokenKind::At,
            )
            | None => false,
            Some(TokenKind::Ident(next)) if next.eq_ignore_ascii_case("as") => {
                matches!(self.peek_n_kind(2), Some(TokenKind::Colon))
            }
            _ => true,
        }
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn is_eof(&self) -> bool {
        matches!(self.peek_kind(), TokenKind::Eof)
    }

    fn check_ident(&self, kw: &str) -> bool {
        matches!(self.peek_kind(), TokenKind::Ident(s) if s.eq_ignore_ascii_case(kw))
    }

    fn eat_ident(&mut self, kw: &str) -> bool {
        if self.check_ident(kw) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn eat_kind(&mut self, kind: &TokenKind) -> bool {
        if self.peek_kind() == kind {
            self.advance();
            true
        } else {
            false
        }
    }

    fn parse_ident_name(&mut self) -> Option<String> {
        match self.peek_kind().clone() {
            TokenKind::Ident(s) | TokenKind::String(s) => {
                self.advance();
                Some(s)
            }
            _ => None,
        }
    }

    fn parse_dotted_name(&mut self) -> Option<String> {
        let mut name = self.parse_ident_name()?;
        while self.eat_kind(&TokenKind::Dot) {
            if let Some(part) = self.parse_ident_name() {
                name.push('.');
                name.push_str(&part);
            }
        }
        Some(name)
    }

    fn qualify_name(&self, raw: &str) -> String {
        if raw.contains('.') {
            return raw.to_owned();
        }
        if let Some(ns) = &self.namespace {
            format!("{ns}.{raw}")
        } else {
            raw.to_owned()
        }
    }

    fn resolve_ref(&self, raw: &str) -> String {
        if let Some((head, rest)) = raw.split_once('.')
            && let Some(target_prefix) = self.aliases.get(head)
        {
            return format!("{target_prefix}.{rest}");
        }
        if let Some(resolved) = self.aliases.get(raw) {
            return resolved.clone();
        }
        raw.to_owned()
    }

    fn parse_annotation_key(&mut self) -> Option<String> {
        let mut key = self.parse_dotted_name()?;
        if self.eat_kind(&TokenKind::Hash)
            && let Some(qual) = self.parse_dotted_name()
        {
            key.push('#');
            key.push_str(&qual);
        }
        Some(key)
    }

    fn parse_annotations(&mut self) -> BTreeMap<String, Value> {
        let mut anns = BTreeMap::new();
        while self.eat_kind(&TokenKind::At) {
            if self.eat_kind(&TokenKind::LParen) {
                // @(key: value, key2: value2)
                while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RParen) {
                    if let Some(key) = self.parse_annotation_key() {
                        let val = if self.eat_kind(&TokenKind::Colon) {
                            self.parse_annotation_value()
                        } else {
                            Value::Bool(true)
                        };
                        anns.insert(key, val);
                    } else {
                        self.advance();
                    }
                    self.eat_kind(&TokenKind::Comma);
                }
                self.eat_kind(&TokenKind::RParen);
            } else if let Some(key) = self.parse_annotation_key() {
                let val = if self.eat_kind(&TokenKind::Colon) {
                    self.parse_annotation_value()
                } else {
                    Value::Bool(true)
                };
                anns.insert(key, val);
            }
        }
        anns
    }

    fn parse_annotation_value(&mut self) -> Value {
        match self.peek_kind().clone() {
            TokenKind::String(s) => {
                self.advance();
                Value::String(s)
            }
            TokenKind::Minus => {
                self.advance();
                if let TokenKind::Number(n) = self.peek_kind().clone() {
                    self.advance();
                    let neg = format!("-{n}");
                    if let Ok(i) = neg.parse::<i64>() {
                        json!(i)
                    } else if let Ok(f) = neg.parse::<f64>() {
                        json!(f)
                    } else {
                        Value::String(neg)
                    }
                } else {
                    Value::String("-".to_owned())
                }
            }
            TokenKind::Number(n) => {
                self.advance();
                if let Ok(i) = n.parse::<i64>() {
                    json!(i)
                } else if let Ok(f) = n.parse::<f64>() {
                    json!(f)
                } else {
                    Value::String(n)
                }
            }
            TokenKind::Hash => {
                self.advance();
                let id = self.parse_dotted_name().unwrap_or_default();
                Value::String(format!("#{id}"))
            }
            TokenKind::At => {
                self.advance();
                let id = self.parse_annotation_key().unwrap_or_default();
                Value::String(format!("@{id}"))
            }
            TokenKind::LParen => {
                self.advance();
                let mut depth = 1usize;
                let mut parts = Vec::new();
                while !self.is_eof() && depth > 0 {
                    let t = self.advance();
                    match t.kind {
                        TokenKind::LParen => {
                            depth += 1;
                            parts.push("(".to_owned());
                        }
                        TokenKind::RParen => {
                            depth -= 1;
                            if depth > 0 {
                                parts.push(")".to_owned());
                            }
                        }
                        TokenKind::Ident(s) | TokenKind::Number(s) => parts.push(s),
                        TokenKind::String(s) => parts.push(format!("'{s}'")),
                        TokenKind::Eq => parts.push("=".to_owned()),
                        TokenKind::Ne => parts.push("!=".to_owned()),
                        TokenKind::Lt => parts.push("<".to_owned()),
                        TokenKind::Le => parts.push("<=".to_owned()),
                        TokenKind::Gt => parts.push(">".to_owned()),
                        TokenKind::Ge => parts.push(">=".to_owned()),
                        TokenKind::Dot => parts.push(".".to_owned()),
                        _ => {}
                    }
                }
                Value::String(parts.join(" "))
            }
            TokenKind::LBracket => {
                self.advance();
                let mut items = Vec::new();
                while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBracket) {
                    items.push(self.parse_annotation_value());
                    self.eat_kind(&TokenKind::Comma);
                }
                self.eat_kind(&TokenKind::RBracket);
                Value::Array(items)
            }
            TokenKind::LBrace => {
                self.advance();
                let mut map = Map::new();
                while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
                    let key_opt = if self.eat_kind(&TokenKind::LBracket) {
                        // Bracketed annotation key like `![@UI.Importance]`
                        let has_at = self.eat_kind(&TokenKind::At);
                        let inner = self.parse_annotation_key();
                        self.eat_kind(&TokenKind::RBracket);
                        inner.map(|k| if has_at { format!("@{k}") } else { k })
                    } else if self.eat_kind(&TokenKind::At) {
                        self.parse_annotation_key().map(|k| format!("@{k}"))
                    } else {
                        self.parse_annotation_key()
                    };
                    if let Some(k) = key_opt {
                        let v = if self.eat_kind(&TokenKind::Colon) {
                            self.parse_annotation_value()
                        } else {
                            Value::Bool(true)
                        };
                        map.insert(k, v);
                    } else {
                        self.advance();
                    }
                    self.eat_kind(&TokenKind::Comma);
                }
                self.eat_kind(&TokenKind::RBrace);
                Value::Object(map)
            }
            TokenKind::Ident(s) => {
                self.advance();
                match s.as_str() {
                    "true" => Value::Bool(true),
                    "false" => Value::Bool(false),
                    "null" => Value::Null,
                    _ => {
                        let mut full = s;
                        while self.eat_kind(&TokenKind::Dot) {
                            if let Some(part) = self.parse_ident_name() {
                                full.push('.');
                                full.push_str(&part);
                            }
                        }
                        Value::String(full)
                    }
                }
            }
            TokenKind::Star => {
                self.advance();
                Value::String("*".to_owned())
            }
            _ => Value::Bool(true),
        }
    }

    fn parse_file(
        &mut self,
        model: &mut CdsModel,
        extends: &mut Vec<PendingExtend>,
        annotates: &mut Vec<PendingAnnotate>,
    ) {
        self.parse_declarations(model, extends, annotates, false);
    }

    fn parse_declarations(
        &mut self,
        model: &mut CdsModel,
        extends: &mut Vec<PendingExtend>,
        annotates: &mut Vec<PendingAnnotate>,
        stop_on_rbrace: bool,
    ) {
        while !self.is_eof() {
            if stop_on_rbrace && matches!(self.peek_kind(), TokenKind::RBrace) {
                break;
            }
            let leading_anns = self.parse_annotations();
            if self.is_eof() || (stop_on_rbrace && matches!(self.peek_kind(), TokenKind::RBrace)) {
                break;
            }
            // Optional `define` / `abstract` keywords before CDS declarations
            self.eat_ident("define");
            self.eat_ident("abstract");

            if self.eat_ident("namespace") {
                if let Some(ns) = self.parse_dotted_name() {
                    self.namespace = Some(ns.clone());
                    if !model.namespaces.contains(&ns) {
                        model.namespaces.push(ns);
                    }
                }
                self.eat_kind(&TokenKind::Semi);
            } else if self.eat_ident("context") {
                if let Some(ctx_name) = self.parse_dotted_name() {
                    let _ctx_anns = self.parse_annotations();
                    let prev_ns = self.namespace.clone();
                    let new_ns = match &prev_ns {
                        Some(parent) if !ctx_name.starts_with(&format!("{parent}.")) => {
                            format!("{parent}.{ctx_name}")
                        }
                        _ => ctx_name,
                    };
                    if !model.namespaces.contains(&new_ns) {
                        model.namespaces.push(new_ns.clone());
                    }
                    self.namespace = Some(new_ns);
                    if self.eat_kind(&TokenKind::LBrace) {
                        self.parse_declarations(model, extends, annotates, true);
                        self.eat_kind(&TokenKind::RBrace);
                    }
                    self.eat_kind(&TokenKind::Semi);
                    self.namespace = prev_ns;
                }
            } else if self.eat_ident("using") {
                self.parse_using();
            } else if self.eat_ident("entity") {
                if let Some(ent) = self.parse_entity(leading_anns, false, false) {
                    model.entities.insert(ent.name.clone(), ent);
                }
            } else if self.eat_ident("view") {
                if let Some(ent) = self.parse_entity(leading_anns, false, true) {
                    model.entities.insert(ent.name.clone(), ent);
                }
            } else if self.eat_ident("event") {
                if let Some(ev) = self.parse_event(leading_anns, false) {
                    model.events.insert(ev.name.clone(), ev);
                }
            } else if self.eat_ident("enum") {
                if let Some(td) = self.parse_standalone_enum(leading_anns) {
                    model.types.insert(td.name.clone(), td);
                }
            } else if self.eat_ident("aspect") {
                if let Some(asp) = self.parse_aspect(leading_anns) {
                    model.aspects.insert(asp.name.clone(), asp);
                }
            } else if self.eat_ident("type") {
                if let Some(td) = self.parse_typedef(leading_anns) {
                    model.types.insert(td.name.clone(), td);
                }
            } else if self.eat_ident("service") {
                if let Some(svc) = self.parse_service(leading_anns) {
                    model.services.insert(svc.name.clone(), svc);
                }
            } else if self.eat_ident("extend") {
                self.parse_extend(leading_anns, extends);
            } else if self.eat_ident("annotate") {
                self.parse_annotate(leading_anns, annotates);
            } else if self.eat_kind(&TokenKind::Semi) {
                continue;
            } else {
                let tok = self.advance();
                self.diagnostics.push(PlaygroundDiagnostic {
                    code: "CDS_UNEXPECTED_TOKEN".to_owned(),
                    severity: DiagnosticSeverity::Warning,
                    message: format!("Skipped unexpected CDS token: {:?}", tok.kind),
                    file: self.file_name.clone(),
                    line: tok.line,
                    column: tok.col,
                    end_line: None,
                    end_column: None,
                    quick_fix: None,
                });
            }
        }
    }

    fn parse_using(&mut self) {
        let mut imports: Vec<(String, Option<String>)> = Vec::new();
        if self.eat_kind(&TokenKind::LBrace) {
            while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
                if let Some(item) = self.parse_dotted_name() {
                    let alias = if self.eat_ident("as") {
                        self.parse_ident_name()
                    } else {
                        None
                    };
                    imports.push((item, alias));
                } else {
                    self.advance();
                }
                self.eat_kind(&TokenKind::Comma);
            }
            self.eat_kind(&TokenKind::RBrace);
        } else if let Some(item) = self.parse_dotted_name() {
            let alias = if self.eat_ident("as") {
                self.parse_ident_name()
            } else {
                None
            };
            imports.push((item, alias));
        }

        if self.eat_ident("from") {
            let _from_path = self.parse_ident_name();
        }
        self.eat_kind(&TokenKind::Semi);

        for (item, alias) in imports {
            if let Some(a) = alias {
                self.aliases.insert(a, item);
            } else {
                let short = item.rsplit('.').next().unwrap_or(&item).to_owned();
                self.aliases.insert(short, item);
            }
        }
    }

    fn parse_entity(
        &mut self,
        mut anns: BTreeMap<String, Value>,
        inside_service: bool,
        force_view: bool,
    ) -> Option<CdsEntity> {
        let raw_name = self.parse_dotted_name()?;
        anns.extend(self.parse_annotations());

        let short_name = raw_name.rsplit('.').next().unwrap_or(&raw_name).to_owned();
        let full_name = if inside_service {
            short_name.clone()
        } else {
            self.qualify_name(&raw_name)
        };

        let mut aspects = Vec::new();
        let mut projection_on = None;
        let mut fields = Vec::new();
        let mut actions = Vec::new();
        let mut is_view = force_view;
        let mut view_def = None;

        // Check `as projection on ...` or `as select from ...`
        if self.eat_ident("as") {
            let is_select = if self.eat_ident("projection") {
                self.eat_ident("on");
                false
            } else if self.eat_ident("select") {
                self.eat_ident("from");
                true
            } else {
                force_view
            };

            if is_select {
                is_view = true;
                let vd = self.parse_select_view_body(&mut anns);
                for col in &vd.columns {
                    fields.push(CdsField {
                        name: col.alias.clone(),
                        is_key: col.is_key,
                        type_name: infer_expr_cds_type(&col.expr),
                        ..CdsField::default()
                    });
                }
                for mf in &vd.mixin_fields {
                    if !fields.iter().any(|f| f.name == mf.name) {
                        fields.push(mf.clone());
                    }
                }
                view_def = Some(vd);
            } else {
                if let Some(target) = self.parse_dotted_name() {
                    projection_on = Some(self.resolve_ref(&target));
                }
                anns.extend(self.parse_annotations());
                // Optional projection list `{ ... }`
                if self.eat_kind(&TokenKind::LBrace) {
                    fields = self.parse_projection_fields();
                }
                // Optional `excluding { ... }`
                if self.eat_ident("excluding") && self.eat_kind(&TokenKind::LBrace) {
                    while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
                        self.advance();
                    }
                    self.eat_kind(&TokenKind::RBrace);
                }
                // Optional `where ...` up to `actions` or `;`
                if self.eat_ident("where") {
                    let _ = self.parse_cds_expr();
                }
            }
        } else {
            // Optional `: aspect1, aspect2`
            if self.eat_kind(&TokenKind::Colon) {
                loop {
                    if let Some(asp) = self.parse_dotted_name() {
                        aspects.push(self.resolve_ref(&asp));
                    }
                    if !self.eat_kind(&TokenKind::Comma) {
                        break;
                    }
                }
            }
            anns.extend(self.parse_annotations());
            if self.eat_kind(&TokenKind::LBrace) {
                fields = self.parse_field_block();
            }
        }

        // Optional `actions { ... }`
        if self.eat_ident("actions") && self.eat_kind(&TokenKind::LBrace) {
            actions = self.parse_actions_block(true);
        }

        self.eat_kind(&TokenKind::Semi);

        Some(CdsEntity {
            name: full_name,
            short_name,
            namespace: self.namespace.clone(),
            aspects,
            fields,
            annotations: anns,
            projection_on,
            actions,
            source_file: self.file_name.clone(),
            is_view,
            view_def,
        })
    }

    fn parse_select_view_body(&mut self, anns: &mut BTreeMap<String, Value>) -> CdsViewDef {
        let raw_source = self.parse_dotted_name().unwrap_or_default();
        let source = self.resolve_ref(&raw_source);
        let source_alias = if self.eat_ident("as")
            || (!self.check_ident("mixin")
                && !self.check_ident("where")
                && !self.check_ident("group")
                && !self.check_ident("having")
                && !self.check_ident("excluding")
                && !self.check_ident("actions")
                && matches!(self.peek_kind(), TokenKind::Ident(_)))
        {
            self.parse_ident_name()
        } else {
            None
        };

        anns.extend(self.parse_annotations());

        let mut mixin_fields = Vec::new();
        // Optional `mixin { ... } into` BEFORE `{ ... }`
        if self.eat_ident("mixin") && self.eat_kind(&TokenKind::LBrace) {
            mixin_fields.extend(self.parse_field_block());
            self.eat_ident("into");
        }

        let mut select_all = false;
        let mut columns = Vec::new();

        if self.eat_kind(&TokenKind::LBrace) {
            while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
                let _col_anns = self.parse_annotations();
                if matches!(self.peek_kind(), TokenKind::RBrace) {
                    break;
                }
                if self.eat_kind(&TokenKind::Star) {
                    select_all = true;
                    self.eat_kind(&TokenKind::Comma);
                    self.eat_kind(&TokenKind::Semi);
                    continue;
                }
                let is_key = if self.is_field_modifier("key") {
                    self.advance();
                    true
                } else {
                    false
                };
                if let Some(expr) = self.parse_cds_expr() {
                    let alias = if self.eat_ident("as") {
                        self.parse_ident_name()
                            .unwrap_or_else(|| default_expr_alias(&expr))
                    } else {
                        default_expr_alias(&expr)
                    };
                    let _trailing = self.parse_annotations();
                    columns.push(CdsViewColumn {
                        expr,
                        alias,
                        is_key,
                    });
                } else {
                    self.advance();
                }
                self.eat_kind(&TokenKind::Comma);
                self.eat_kind(&TokenKind::Semi);
            }
            self.eat_kind(&TokenKind::RBrace);
        }

        // Also support `mixin { ... }` after `{ ... }`
        if self.eat_ident("mixin") && self.eat_kind(&TokenKind::LBrace) {
            mixin_fields.extend(self.parse_field_block());
        }

        // Optional `excluding { ... }`
        let mut excluding = Vec::new();
        if self.eat_ident("excluding") && self.eat_kind(&TokenKind::LBrace) {
            while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
                if let Some(ex) = self.parse_ident_name() {
                    excluding.push(ex);
                } else {
                    self.advance();
                }
                self.eat_kind(&TokenKind::Comma);
            }
            self.eat_kind(&TokenKind::RBrace);
        }

        // Optional `where <expr>`
        let where_expr = if self.eat_ident("where") {
            self.parse_cds_expr()
        } else {
            None
        };

        // Optional `group by <col>, ...`
        let mut group_by = Vec::new();
        if self.eat_ident("group") {
            self.eat_ident("by");
            while !self.is_eof()
                && !matches!(self.peek_kind(), TokenKind::Semi | TokenKind::RBrace)
                && !self.check_ident("having")
                && !self.check_ident("order")
                && !self.check_ident("actions")
            {
                if let Some(gb) = self.parse_dotted_name() {
                    group_by.push(gb);
                } else {
                    break;
                }
                if !self.eat_kind(&TokenKind::Comma) {
                    break;
                }
            }
        }

        // Optional `having <expr>`
        let having_expr = if self.eat_ident("having") {
            self.parse_cds_expr()
        } else {
            None
        };

        CdsViewDef {
            source,
            source_alias,
            select_all,
            columns,
            excluding,
            where_expr,
            group_by,
            having_expr,
            mixin_fields,
        }
    }

    fn parse_event(
        &mut self,
        mut anns: BTreeMap<String, Value>,
        inside_service: bool,
    ) -> Option<CdsEvent> {
        let raw_name = self.parse_dotted_name()?;
        anns.extend(self.parse_annotations());
        let name = if inside_service {
            raw_name.rsplit('.').next().unwrap_or(&raw_name).to_owned()
        } else {
            self.qualify_name(&raw_name)
        };
        let mut fields = Vec::new();
        if self.eat_kind(&TokenKind::Colon) {
            let mut f = CdsField {
                name: "payload".to_owned(),
                ..CdsField::default()
            };
            self.parse_field_type(&mut f);
            fields.push(f);
        } else if self.eat_kind(&TokenKind::LBrace) {
            fields = self.parse_field_block();
        }
        self.eat_kind(&TokenKind::Semi);
        Some(CdsEvent {
            name,
            fields,
            annotations: anns,
        })
    }

    fn parse_standalone_enum(&mut self, mut anns: BTreeMap<String, Value>) -> Option<CdsTypeDef> {
        let raw_name = self.parse_dotted_name()?;
        let name = self.qualify_name(&raw_name);
        anns.extend(self.parse_annotations());
        let enum_values = if self.eat_kind(&TokenKind::LBrace) {
            self.parse_enum_block()
        } else {
            BTreeMap::new()
        };
        self.eat_kind(&TokenKind::Semi);
        Some(CdsTypeDef {
            name,
            base_type: "String".to_owned(),
            type_args: Vec::new(),
            fields: Vec::new(),
            annotations: anns,
            enum_values,
            target: None,
            is_many: false,
        })
    }

    fn parse_enum_block(&mut self) -> BTreeMap<String, Value> {
        let mut vals = BTreeMap::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
            let _anns = self.parse_annotations();
            if matches!(self.peek_kind(), TokenKind::RBrace) {
                break;
            }
            if let Some(key) = self.parse_ident_name() {
                let val = if self.eat_kind(&TokenKind::Eq) {
                    self.parse_annotation_value()
                } else {
                    Value::String(key.clone())
                };
                vals.insert(key, val);
            } else {
                self.advance();
            }
            self.eat_kind(&TokenKind::Semi);
            self.eat_kind(&TokenKind::Comma);
        }
        self.eat_kind(&TokenKind::RBrace);
        vals
    }

    fn parse_cds_expr(&mut self) -> Option<CdsExpr> {
        self.parse_expr_or()
    }

    fn parse_expr_or(&mut self) -> Option<CdsExpr> {
        let mut left = self.parse_expr_and()?;
        while self.eat_ident("or") {
            let right = self.parse_expr_and()?;
            left = CdsExpr::Binary {
                op: CdsBinOp::Or,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Some(left)
    }

    fn parse_expr_and(&mut self) -> Option<CdsExpr> {
        let mut left = self.parse_expr_not()?;
        while self.eat_ident("and") {
            let right = self.parse_expr_not()?;
            left = CdsExpr::Binary {
                op: CdsBinOp::And,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Some(left)
    }

    fn parse_expr_not(&mut self) -> Option<CdsExpr> {
        if self.eat_ident("not") {
            let inner = self.parse_expr_not()?;
            return Some(CdsExpr::Unary {
                op: CdsUnaryOp::Not,
                expr: Box::new(inner),
            });
        }
        self.parse_expr_cmp()
    }

    fn parse_expr_cmp(&mut self) -> Option<CdsExpr> {
        let mut left = self.parse_expr_add()?;
        loop {
            if self.eat_ident("is") {
                let negated = self.eat_ident("not");
                self.eat_ident("null");
                left = CdsExpr::Binary {
                    op: if negated { CdsBinOp::Ne } else { CdsBinOp::Eq },
                    left: Box::new(left),
                    right: Box::new(CdsExpr::Literal(Value::Null)),
                };
                continue;
            }
            let op = match self.peek_kind() {
                TokenKind::Eq => Some(CdsBinOp::Eq),
                TokenKind::Ne => Some(CdsBinOp::Ne),
                TokenKind::Lt => Some(CdsBinOp::Lt),
                TokenKind::Le => Some(CdsBinOp::Le),
                TokenKind::Gt => Some(CdsBinOp::Gt),
                TokenKind::Ge => Some(CdsBinOp::Ge),
                _ => None,
            };
            let Some(op) = op else { break };
            self.advance();
            let right = self.parse_expr_add()?;
            left = CdsExpr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Some(left)
    }

    fn parse_expr_add(&mut self) -> Option<CdsExpr> {
        let mut left = self.parse_expr_mul()?;
        loop {
            let op = match self.peek_kind() {
                TokenKind::Plus => Some(CdsBinOp::Add),
                TokenKind::Minus => Some(CdsBinOp::Sub),
                TokenKind::PipePipe => Some(CdsBinOp::Concat),
                _ => None,
            };
            let Some(op) = op else { break };
            self.advance();
            let right = self.parse_expr_mul()?;
            left = CdsExpr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Some(left)
    }

    fn parse_expr_mul(&mut self) -> Option<CdsExpr> {
        let mut left = self.parse_expr_unary()?;
        loop {
            let op = match self.peek_kind() {
                TokenKind::Star => Some(CdsBinOp::Mul),
                TokenKind::Slash => Some(CdsBinOp::Div),
                TokenKind::Percent => Some(CdsBinOp::Mod),
                _ => None,
            };
            let Some(op) = op else { break };
            self.advance();
            let right = self.parse_expr_unary()?;
            left = CdsExpr::Binary {
                op,
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Some(left)
    }

    fn parse_expr_unary(&mut self) -> Option<CdsExpr> {
        if self.eat_kind(&TokenKind::Minus) {
            let inner = self.parse_expr_unary()?;
            return Some(CdsExpr::Unary {
                op: CdsUnaryOp::Neg,
                expr: Box::new(inner),
            });
        }
        if self.eat_kind(&TokenKind::Plus) {
            return self.parse_expr_unary();
        }
        self.parse_expr_primary()
    }

    fn parse_expr_primary(&mut self) -> Option<CdsExpr> {
        if self.eat_ident("case") {
            let mut whens = Vec::new();
            let mut else_expr = None;
            while !self.is_eof() && !self.check_ident("end") {
                if self.eat_ident("when") {
                    let cond = self.parse_cds_expr()?;
                    self.eat_ident("then");
                    let val = self.parse_cds_expr()?;
                    whens.push((cond, val));
                } else if self.eat_ident("else") {
                    else_expr = self.parse_cds_expr().map(Box::new);
                } else {
                    break;
                }
            }
            self.eat_ident("end");
            return Some(CdsExpr::Case { whens, else_expr });
        }

        if self.eat_kind(&TokenKind::LParen) {
            let inner = self.parse_cds_expr()?;
            self.eat_kind(&TokenKind::RParen);
            return Some(inner);
        }

        if self.eat_kind(&TokenKind::LBracket) {
            let mut items = Vec::new();
            while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBracket) {
                items.push(self.parse_annotation_value());
                self.eat_kind(&TokenKind::Comma);
            }
            self.eat_kind(&TokenKind::RBracket);
            return Some(CdsExpr::Literal(Value::Array(items)));
        }

        match self.peek_kind().clone() {
            TokenKind::String(s) => {
                self.advance();
                Some(CdsExpr::Literal(Value::String(s)))
            }
            TokenKind::Number(n) => {
                self.advance();
                let val = if let Ok(i) = n.parse::<i64>() {
                    json!(i)
                } else if let Ok(f) = n.parse::<f64>() {
                    json!(f)
                } else {
                    Value::String(n)
                };
                Some(CdsExpr::Literal(val))
            }
            TokenKind::Ident(s) => {
                self.advance();
                match s.to_ascii_lowercase().as_str() {
                    "true" => return Some(CdsExpr::Literal(Value::Bool(true))),
                    "false" => return Some(CdsExpr::Literal(Value::Bool(false))),
                    "null" => return Some(CdsExpr::Literal(Value::Null)),
                    _ => {}
                }
                // Check function / aggregate call: `count(*)`, `sum(stock)`, `COSINE_SIMILARITY(...)`
                if self.eat_kind(&TokenKind::LParen) {
                    let lower = s.to_ascii_lowercase();
                    if matches!(lower.as_str(), "count" | "sum" | "avg" | "min" | "max") {
                        let arg = if self.eat_kind(&TokenKind::Star) {
                            None
                        } else if !matches!(self.peek_kind(), TokenKind::RParen) {
                            self.parse_cds_expr().map(Box::new)
                        } else {
                            None
                        };
                        self.eat_kind(&TokenKind::RParen);
                        return Some(CdsExpr::Aggregate { func: lower, arg });
                    }
                    let mut args = Vec::new();
                    while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RParen) {
                        if let Some(a) = self.parse_cds_expr() {
                            args.push(a);
                        } else {
                            self.advance();
                        }
                        if !self.eat_kind(&TokenKind::Comma) {
                            break;
                        }
                    }
                    self.eat_kind(&TokenKind::RParen);
                    return Some(CdsExpr::Call { name: s, args });
                }

                let mut path = vec![s];
                while self.eat_kind(&TokenKind::Dot) {
                    if let Some(part) = self.parse_ident_name() {
                        path.push(part);
                    }
                }
                Some(CdsExpr::Path(path))
            }
            _ => None,
        }
    }

    fn parse_projection_fields(&mut self) -> Vec<CdsField> {
        let mut fields = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
            let mut anns = self.parse_annotations();
            if self.eat_kind(&TokenKind::Star) {
                self.eat_kind(&TokenKind::Comma);
                self.eat_kind(&TokenKind::Semi);
                continue;
            }
            if matches!(self.peek_kind(), TokenKind::RBrace) {
                break;
            }
            let mut is_key = false;
            let mut is_virtual = false;
            let mut is_localized = false;
            loop {
                if self.is_field_modifier("key") {
                    self.advance();
                    is_key = true;
                } else if self.is_field_modifier("virtual") {
                    self.advance();
                    is_virtual = true;
                } else if self.is_field_modifier("localized") {
                    self.advance();
                    is_localized = true;
                } else {
                    break;
                }
            }
            if let Some(fname) = self.parse_dotted_name() {
                let alias = if self.eat_ident("as") {
                    self.parse_ident_name()
                } else {
                    None
                };
                let mut type_name = String::new();
                let mut type_args = Vec::new();
                let mut redirected_to = None;
                if self.eat_kind(&TokenKind::Colon) {
                    if self.eat_ident("redirected") {
                        self.eat_ident("to");
                        if let Some(tgt) = self.parse_dotted_name() {
                            redirected_to = Some(self.resolve_ref(&tgt));
                        }
                    } else {
                        if self.eat_ident("virtual") {
                            is_virtual = true;
                        }
                        if self.eat_ident("localized") {
                            is_localized = true;
                        }
                        let (tn, ta) = self.parse_simple_type();
                        type_name = tn;
                        type_args = ta;
                    }
                }
                anns.extend(self.parse_annotations());
                fields.push(CdsField {
                    name: alias.unwrap_or(fname),
                    is_key,
                    type_name,
                    type_args,
                    annotations: anns,
                    is_virtual,
                    is_localized,
                    redirected_to,
                    ..CdsField::default()
                });
            } else {
                self.advance();
            }
            self.eat_kind(&TokenKind::Comma);
            self.eat_kind(&TokenKind::Semi);
        }
        self.eat_kind(&TokenKind::RBrace);
        fields
    }

    fn parse_field_block(&mut self) -> Vec<CdsField> {
        let mut fields = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
            let mut anns = self.parse_annotations();
            if matches!(self.peek_kind(), TokenKind::RBrace) {
                break;
            }
            let mut is_key = false;
            let mut is_virtual = false;
            let mut is_localized = false;
            loop {
                if self.is_field_modifier("key") {
                    self.advance();
                    is_key = true;
                } else if self.is_field_modifier("virtual") {
                    self.advance();
                    is_virtual = true;
                } else if self.is_field_modifier("localized") {
                    self.advance();
                    is_localized = true;
                } else {
                    break;
                }
            }
            let Some(name) = self.parse_ident_name() else {
                self.advance();
                continue;
            };
            anns.extend(self.parse_annotations());

            let mut field = CdsField {
                name,
                is_key,
                is_virtual,
                is_localized,
                annotations: anns,
                ..CdsField::default()
            };

            if self.eat_kind(&TokenKind::Colon) {
                self.parse_field_type(&mut field);
            } else if self.eat_kind(&TokenKind::LBrace) {
                // Inline structure: skip nested block for simplicity
                let _nested = self.parse_field_block();
                field.type_name = "String".to_owned();
            }

            // Modifiers after type: `not null`, `default <val>`, trailing annotations
            loop {
                if self.eat_ident("not") {
                    self.eat_ident("null");
                    field.not_null = true;
                } else if self.eat_ident("null") {
                    // nullable explicit
                } else if self.eat_ident("default") {
                    field.default_value = Some(self.parse_annotation_value());
                } else if matches!(self.peek_kind(), TokenKind::At) {
                    let extra = self.parse_annotations();
                    field.annotations.extend(extra);
                } else {
                    break;
                }
            }

            self.eat_kind(&TokenKind::Semi);
            fields.push(field);
        }
        self.eat_kind(&TokenKind::RBrace);
        fields
    }

    fn parse_field_type(&mut self, field: &mut CdsField) {
        loop {
            if self.eat_ident("localized") {
                field.is_localized = true;
            } else if self.eat_ident("virtual") {
                field.is_virtual = true;
            } else {
                break;
            }
        }
        if self.eat_ident("Association") || self.eat_ident("Composition") {
            let prev = self.tokens[self.pos.saturating_sub(1)].kind.clone();
            field.type_name = match prev {
                TokenKind::Ident(s) => s,
                _ => "Association".to_owned(),
            };
            self.eat_ident("to");
            self.eat_ident("of");
            if self.eat_ident("many") {
                field.is_many = true;
            } else {
                self.eat_ident("one");
            }
            if let Some(target) = self.parse_dotted_name() {
                field.target = Some(self.resolve_ref(&target));
            }
            if self.eat_ident("on") {
                let mut cond = Vec::new();
                while !self.is_eof()
                    && !matches!(
                        self.peek_kind(),
                        TokenKind::Semi | TokenKind::RBrace | TokenKind::At
                    )
                {
                    let t = self.advance();
                    let s = match t.kind {
                        TokenKind::Ident(x) => x,
                        TokenKind::Number(x) => x,
                        TokenKind::String(x) => format!("'{x}'"),
                        TokenKind::Dot => ".".to_owned(),
                        TokenKind::Eq => "=".to_owned(),
                        _ => continue,
                    };
                    cond.push(s);
                }
                field.on_condition = Some(cond.join(" ").replace(" . ", "."));
            }
            return;
        }

        if self.eat_kind(&TokenKind::LBrace) {
            let _nested = self.parse_field_block();
            field.type_name = "String".to_owned();
            return;
        }

        if self.eat_ident("many") || self.eat_ident("array") {
            self.eat_ident("of");
            field.is_many = true;
        }

        if self.eat_ident("enum") {
            field.type_name = "String".to_owned();
            if self.eat_kind(&TokenKind::LBrace) {
                field.enum_values = self.parse_enum_block();
            }
            return;
        }

        let (tname, targs) = self.parse_simple_type();
        field.type_name = tname;
        field.type_args = targs;

        if self.eat_ident("enum") && self.eat_kind(&TokenKind::LBrace) {
            field.enum_values = self.parse_enum_block();
        }
    }

    fn parse_simple_type(&mut self) -> (String, Vec<String>) {
        let Some(tname) = self.parse_dotted_name() else {
            return ("String".to_owned(), Vec::new());
        };
        let mut args = Vec::new();
        if self.eat_kind(&TokenKind::LParen) {
            while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RParen) {
                match self.peek_kind().clone() {
                    TokenKind::Number(n) | TokenKind::Ident(n) | TokenKind::String(n) => {
                        self.advance();
                        args.push(n);
                    }
                    _ => {
                        self.advance();
                    }
                }
                self.eat_kind(&TokenKind::Comma);
            }
            self.eat_kind(&TokenKind::RParen);
        }
        (tname, args)
    }

    fn parse_aspect(&mut self, mut anns: BTreeMap<String, Value>) -> Option<CdsAspect> {
        let raw_name = self.parse_dotted_name()?;
        let name = self.qualify_name(&raw_name);
        anns.extend(self.parse_annotations());
        let fields = if self.eat_kind(&TokenKind::LBrace) {
            self.parse_field_block()
        } else {
            Vec::new()
        };
        self.eat_kind(&TokenKind::Semi);
        Some(CdsAspect {
            name,
            fields,
            annotations: anns,
        })
    }

    fn parse_typedef(&mut self, mut anns: BTreeMap<String, Value>) -> Option<CdsTypeDef> {
        let raw_name = self.parse_dotted_name()?;
        let name = self.qualify_name(&raw_name);
        anns.extend(self.parse_annotations());
        let mut base_type = String::new();
        let mut type_args = Vec::new();
        let mut fields = Vec::new();
        let mut enum_values = BTreeMap::new();
        let mut target = None;
        let mut is_many = false;

        if self.eat_kind(&TokenKind::Colon) {
            if self.check_ident("Association") || self.check_ident("Composition") {
                let mut tmp = CdsField::default();
                self.parse_field_type(&mut tmp);
                base_type = tmp.type_name;
                type_args = tmp.type_args;
                target = tmp.target;
                is_many = tmp.is_many;
            } else if self.eat_ident("enum") {
                base_type = "String".to_owned();
                if self.eat_kind(&TokenKind::LBrace) {
                    enum_values = self.parse_enum_block();
                }
            } else {
                if self.eat_ident("many") || self.eat_ident("array") {
                    self.eat_ident("of");
                    is_many = true;
                }
                if self.eat_kind(&TokenKind::LBrace) {
                    fields = self.parse_field_block();
                } else {
                    let (bt, args) = self.parse_simple_type();
                    base_type = bt;
                    type_args = args;
                    if self.eat_ident("enum") && self.eat_kind(&TokenKind::LBrace) {
                        enum_values = self.parse_enum_block();
                    }
                }
            }
        }
        if enum_values.is_empty() && self.eat_ident("enum") && self.eat_kind(&TokenKind::LBrace) {
            if base_type.is_empty() {
                base_type = "String".to_owned();
            }
            enum_values = self.parse_enum_block();
        }
        if fields.is_empty() && self.eat_kind(&TokenKind::LBrace) {
            fields = self.parse_field_block();
        }
        // Optional trailing modifiers & annotations on typedef
        loop {
            if self.eat_ident("not") {
                self.eat_ident("null");
            } else if self.eat_ident("null") {
                // explicit nullable
            } else if self.eat_ident("default") {
                let _ = self.parse_annotation_value();
            } else if matches!(self.peek_kind(), TokenKind::At) {
                let extra = self.parse_annotations();
                anns.extend(extra);
            } else {
                break;
            }
        }
        self.eat_kind(&TokenKind::Semi);
        Some(CdsTypeDef {
            name,
            base_type,
            type_args,
            fields,
            annotations: anns,
            enum_values,
            target,
            is_many,
        })
    }

    fn parse_service(&mut self, mut anns: BTreeMap<String, Value>) -> Option<CdsService> {
        let raw_name = self.parse_dotted_name()?;
        let short_name = raw_name.rsplit('.').next().unwrap_or(&raw_name).to_owned();
        anns.extend(self.parse_annotations());

        let mut entities = Vec::new();
        let mut actions = Vec::new();
        let mut events = Vec::new();

        if self.eat_kind(&TokenKind::LBrace) {
            while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
                let item_anns = self.parse_annotations();
                if matches!(self.peek_kind(), TokenKind::RBrace) {
                    break;
                }
                self.eat_ident("define");
                self.eat_ident("abstract");
                if self.eat_ident("entity") {
                    if let Some(ent) = self.parse_entity(item_anns, true, false) {
                        entities.push(ent);
                    }
                } else if self.eat_ident("view") {
                    if let Some(ent) = self.parse_entity(item_anns, true, true) {
                        entities.push(ent);
                    }
                } else if self.eat_ident("event") {
                    if let Some(ev) = self.parse_event(item_anns, true) {
                        events.push(ev);
                    }
                } else if self.eat_ident("action") {
                    if let Some(act) = self.parse_action(ActionKind::Action, item_anns, false) {
                        actions.push(act);
                    }
                } else if self.eat_ident("function") {
                    if let Some(act) = self.parse_action(ActionKind::Function, item_anns, false) {
                        actions.push(act);
                    }
                } else if self.eat_ident("type") {
                    let _ = self.parse_typedef(item_anns);
                } else if self.eat_kind(&TokenKind::Semi) {
                    continue;
                } else {
                    self.advance();
                }
            }
            self.eat_kind(&TokenKind::RBrace);
        }
        self.eat_kind(&TokenKind::Semi);

        let path = annotation_get(&anns, "path")
            .and_then(Value::as_str)
            .map(|p| {
                if p.starts_with('/') {
                    p.to_owned()
                } else {
                    format!("/{p}")
                }
            })
            .unwrap_or_else(|| format!("/odata/v4/{}", service_slug(&short_name)));

        Some(CdsService {
            name: raw_name,
            short_name,
            path,
            entities,
            actions,
            events,
            annotations: anns,
            source_file: self.file_name.clone(),
        })
    }

    fn parse_actions_block(&mut self, is_bound: bool) -> Vec<CdsAction> {
        let mut actions = Vec::new();
        while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
            let anns = self.parse_annotations();
            if self.eat_ident("action") {
                if let Some(a) = self.parse_action(ActionKind::Action, anns, is_bound) {
                    actions.push(a);
                }
            } else if self.eat_ident("function") {
                if let Some(a) = self.parse_action(ActionKind::Function, anns, is_bound) {
                    actions.push(a);
                }
            } else if self.eat_kind(&TokenKind::Semi) {
                continue;
            } else {
                self.advance();
            }
        }
        self.eat_kind(&TokenKind::RBrace);
        actions
    }

    fn parse_action(
        &mut self,
        kind: ActionKind,
        mut anns: BTreeMap<String, Value>,
        is_bound: bool,
    ) -> Option<CdsAction> {
        let name = self.parse_ident_name()?;
        anns.extend(self.parse_annotations());
        let mut params = Vec::new();
        if self.eat_kind(&TokenKind::LParen) {
            while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RParen) {
                let _p_anns = self.parse_annotations();
                if let Some(pname) = self.parse_ident_name() {
                    let mut is_array = false;
                    let (mut tname, mut targs) = ("String".to_owned(), Vec::new());
                    if self.eat_kind(&TokenKind::Colon) {
                        if self.eat_ident("array") || self.eat_ident("many") {
                            self.eat_ident("of");
                            is_array = true;
                        }
                        (tname, targs) = self.parse_simple_type();
                    }
                    params.push(CdsParam {
                        name: pname,
                        type_name: tname,
                        type_args: targs,
                        is_array,
                    });
                } else {
                    self.advance();
                }
                self.eat_kind(&TokenKind::Comma);
            }
            self.eat_kind(&TokenKind::RParen);
        }

        let returns = if self.eat_ident("returns") {
            let mut is_array = false;
            if self.eat_ident("array") || self.eat_ident("many") {
                self.eat_ident("of");
                is_array = true;
            }
            if self.eat_kind(&TokenKind::LBrace) {
                let fields = self.parse_field_block();
                Some(CdsReturnType {
                    is_array,
                    type_name: None,
                    fields,
                })
            } else {
                let (tname, _) = self.parse_simple_type();
                Some(CdsReturnType {
                    is_array,
                    type_name: Some(self.resolve_ref(&tname)),
                    fields: Vec::new(),
                })
            }
        } else {
            None
        };

        self.eat_kind(&TokenKind::Semi);
        Some(CdsAction {
            name,
            kind,
            params,
            returns,
            annotations: anns,
            is_bound,
        })
    }

    fn parse_extend(
        &mut self,
        mut anns: BTreeMap<String, Value>,
        extends: &mut Vec<PendingExtend>,
    ) {
        self.eat_ident("entity");
        self.eat_ident("aspect");
        self.eat_ident("service");
        let Some(raw_target) = self.parse_dotted_name() else {
            return;
        };
        let target = self.resolve_ref(&raw_target);
        self.eat_ident("with");
        anns.extend(self.parse_annotations());
        let fields = if self.eat_kind(&TokenKind::LBrace) {
            self.parse_field_block()
        } else {
            Vec::new()
        };
        self.eat_kind(&TokenKind::Semi);
        extends.push(PendingExtend {
            target,
            fields,
            annotations: anns,
        });
    }

    fn parse_annotate(
        &mut self,
        mut anns: BTreeMap<String, Value>,
        annotates: &mut Vec<PendingAnnotate>,
    ) {
        let Some(raw_target) = self.parse_dotted_name() else {
            return;
        };
        let target = self.resolve_ref(&raw_target);
        // Support colon element-path syntax: `annotate cuid:ID with @title: 'ID';`
        let mut element_path: Option<String> = None;
        if self.eat_kind(&TokenKind::Colon) {
            let mut segs = Vec::new();
            if let Some(first) = self.parse_dotted_name() {
                segs.push(first);
            }
            while self.eat_kind(&TokenKind::Colon) {
                if let Some(next) = self.parse_dotted_name() {
                    segs.push(next);
                }
            }
            if !segs.is_empty() {
                element_path = Some(segs.join("."));
            }
        }
        self.eat_ident("with");
        anns.extend(self.parse_annotations());

        let mut field_annotations = BTreeMap::new();
        if let Some(ep) = element_path {
            // Annotations apply to the targeted element rather than the parent entity/aspect
            let elem_anns = std::mem::take(&mut anns);
            if !elem_anns.is_empty() {
                field_annotations
                    .entry(ep.clone())
                    .or_insert_with(BTreeMap::new)
                    .extend(elem_anns);
            }
            if self.eat_kind(&TokenKind::LBrace) {
                while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
                    let mut sub_anns = self.parse_annotations();
                    if let Some(sub) = self.parse_ident_name() {
                        sub_anns.extend(self.parse_annotations());
                        field_annotations
                            .entry(format!("{ep}.{sub}"))
                            .or_insert_with(BTreeMap::new)
                            .extend(sub_anns);
                    } else {
                        self.advance();
                    }
                    self.eat_kind(&TokenKind::Semi);
                    self.eat_kind(&TokenKind::Comma);
                }
                self.eat_kind(&TokenKind::RBrace);
            }
        } else if self.eat_kind(&TokenKind::LBrace) {
            while !self.is_eof() && !matches!(self.peek_kind(), TokenKind::RBrace) {
                let mut f_anns = self.parse_annotations();
                if matches!(self.peek_kind(), TokenKind::RBrace) {
                    break;
                }
                if let Some(fname) = self.parse_ident_name() {
                    f_anns.extend(self.parse_annotations());
                    field_annotations
                        .entry(fname)
                        .or_insert_with(BTreeMap::new)
                        .extend(f_anns);
                } else {
                    self.advance();
                }
                self.eat_kind(&TokenKind::Semi);
                self.eat_kind(&TokenKind::Comma);
            }
            self.eat_kind(&TokenKind::RBrace);
        }
        self.eat_kind(&TokenKind::Semi);
        annotates.push(PendingAnnotate {
            target,
            annotations: anns,
            field_annotations,
        });
    }
}

/// Parse a standalone CDS/SQL expression (reused by `.hdbview`, `.hdbcalculationview`, and CQL).
pub fn parse_cds_expr_str(src: &str) -> Option<CdsExpr> {
    let mut parser = FileParser::new("<expr>", src);
    parser.parse_cds_expr()
}

fn default_expr_alias(expr: &CdsExpr) -> String {
    match expr {
        CdsExpr::Path(parts) => {
            if parts.len() == 1 {
                parts[0].clone()
            } else {
                parts.join("_")
            }
        }
        CdsExpr::Aggregate { func, arg } => match arg.as_deref() {
            Some(a) => format!("{func}_{}", default_expr_alias(a)),
            None => format!("{func}_all"),
        },
        CdsExpr::Call { name, .. } => name.clone(),
        _ => "expr".to_owned(),
    }
}

fn infer_expr_cds_type(expr: &CdsExpr) -> String {
    match expr {
        CdsExpr::Literal(Value::Bool(_)) => "Boolean".to_owned(),
        CdsExpr::Literal(Value::Number(n)) => {
            if n.is_i64() {
                "Integer".to_owned()
            } else {
                "Decimal".to_owned()
            }
        }
        CdsExpr::Literal(Value::String(_)) => "String".to_owned(),
        CdsExpr::Aggregate { func, .. } => match func.as_str() {
            "count" => "Integer".to_owned(),
            _ => "Decimal".to_owned(),
        },
        CdsExpr::Binary { op, .. } => match op {
            CdsBinOp::Add | CdsBinOp::Sub | CdsBinOp::Mul | CdsBinOp::Div | CdsBinOp::Mod => {
                "Decimal".to_owned()
            }
            CdsBinOp::Concat => "String".to_owned(),
            _ => "Boolean".to_owned(),
        },
        CdsExpr::Call { name, .. } if name.eq_ignore_ascii_case("COSINE_SIMILARITY") => {
            "Double".to_owned()
        }
        CdsExpr::Case {
            whens, else_expr, ..
        } => whens
            .first()
            .map(|(_, v)| infer_expr_cds_type(v))
            .or_else(|| else_expr.as_deref().map(infer_expr_cds_type))
            .unwrap_or_else(|| "String".to_owned()),
        _ => "String".to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Workspace CDS Compiler
// ---------------------------------------------------------------------------

pub fn parse_cds_workspace(files: &[WorkspaceFile]) -> (CdsModel, Vec<PlaygroundDiagnostic>) {
    let mut model = CdsModel::default();
    let mut diagnostics = Vec::new();
    let mut extends = Vec::new();
    let mut annotates = Vec::new();

    // Register built-in @sap/cds/common aspects
    register_common_aspects(&mut model);

    // Parse db/ schema files first so services can resolve projections
    let mut cds_files: Vec<&WorkspaceFile> = files
        .iter()
        .filter(|f| f.name.to_ascii_lowercase().ends_with(".cds"))
        .collect();
    cds_files.sort_by_key(|f| {
        let lower = f.name.to_ascii_lowercase();
        if lower.starts_with("db/") || lower.contains("schema") {
            0
        } else {
            1
        }
    });

    for file in &cds_files {
        let mut parser = FileParser::new(&file.name, &file.content);
        parser.parse_file(&mut model, &mut extends, &mut annotates);
        diagnostics.extend(parser.diagnostics);
    }

    // Auto-register built-in `@sap/cds/common` & `@sap/cds-common-content` entities when referenced
    if workspace_references_sap_common(&cds_files, &model) {
        register_common_entities(&mut model);
    }

    // Apply `extend` directives
    for ext in extends {
        if let Some(ent) = find_entity_mut(&mut model, &ext.target) {
            ent.annotations.extend(ext.annotations);
            for f in ext.fields {
                if let Some(existing) = ent.fields.iter_mut().find(|x| x.name == f.name) {
                    *existing = f;
                } else {
                    ent.fields.push(f);
                }
            }
        }
    }

    // Apply aspect-targeting `annotate` directives before aspect expansion
    // (e.g. `annotate cuid:ID with @title: 'ID';`)
    for ann in &annotates {
        let lower_t = ann.target.to_ascii_lowercase();
        let short_t = ann
            .target
            .rsplit('.')
            .next()
            .unwrap_or(&ann.target)
            .to_ascii_lowercase();
        for asp in model.aspects.values_mut() {
            let asp_short = asp
                .name
                .rsplit('.')
                .next()
                .unwrap_or(&asp.name)
                .to_ascii_lowercase();
            if asp.name.to_ascii_lowercase() == lower_t || asp_short == short_t {
                asp.annotations.extend(ann.annotations.clone());
                for (fname, fanns) in &ann.field_annotations {
                    if let Some(field) = asp
                        .fields
                        .iter_mut()
                        .find(|f| f.name.eq_ignore_ascii_case(fname))
                    {
                        field.annotations.extend(fanns.clone());
                    }
                }
            }
        }
    }

    // Expand aspects (`cuid`, `managed`, custom aspects) on concrete entities
    let aspects_snapshot = model.aspects.clone();
    for ent in model.entities.values_mut() {
        expand_entity_aspects(ent, &aspects_snapshot);
    }
    for svc in model.services.values_mut() {
        for ent in &mut svc.entities {
            expand_entity_aspects(ent, &aspects_snapshot);
        }
    }

    // Resolve `view ... as select from ...` field inheritance for top-level views
    let base_snapshot_for_views = model.entities.clone();
    for ent in model.entities.values_mut() {
        resolve_view_entity_fields(ent, &base_snapshot_for_views);
    }

    // Resolve `projection on` targets and inline service views in service entities
    let base_entities = model.entities.clone();
    for svc in model.services.values_mut() {
        for ent in &mut svc.entities {
            if ent.is_view && ent.view_def.is_some() {
                resolve_view_entity_fields(ent, &base_entities);
            }
            if let Some(target_ref) = &ent.projection_on {
                let resolved_base = base_entities.get(target_ref).or_else(|| {
                    let lower = target_ref.to_ascii_lowercase();
                    let short = target_ref
                        .rsplit('.')
                        .next()
                        .unwrap_or(target_ref)
                        .to_ascii_lowercase();
                    base_entities.values().find(|b| {
                        b.name.to_ascii_lowercase() == lower
                            || b.short_name.to_ascii_lowercase() == short
                    })
                });
                if let Some(base) = resolved_base {
                    ent.projection_on = Some(base.name.clone());
                    if base.is_view && ent.view_def.is_none() {
                        ent.is_view = true;
                        ent.view_def = base.view_def.clone();
                    }
                    let mut merged_anns = base.annotations.clone();
                    merged_anns.extend(ent.annotations.clone());
                    ent.annotations = merged_anns;

                    if ent.fields.is_empty() {
                        ent.fields = base.fields.clone();
                    } else {
                        // Merge projection overrides with base fields
                        let overrides = std::mem::take(&mut ent.fields);
                        let mut merged_fields = base.fields.clone();
                        for ov in overrides {
                            if let Some(existing) =
                                merged_fields.iter_mut().find(|f| f.name == ov.name)
                            {
                                existing.annotations.extend(ov.annotations);
                                if ov.is_virtual {
                                    existing.is_virtual = true;
                                }
                                if ov.is_localized {
                                    existing.is_localized = true;
                                }
                                if let Some(redir) = ov.redirected_to {
                                    existing.target = Some(redir.clone());
                                    existing.redirected_to = Some(redir);
                                }
                                if !ov.type_name.is_empty() {
                                    existing.type_name = ov.type_name;
                                    existing.type_args = ov.type_args;
                                }
                            } else {
                                merged_fields.push(ov);
                            }
                        }
                        ent.fields = merged_fields;
                    }
                }
            }
        }
    }

    // Apply `annotate` directives
    for ann in annotates {
        if let Some(svc) = find_service_mut(&mut model, &ann.target) {
            svc.annotations.extend(ann.annotations.clone());
            if let Some(p) = annotation_get(&svc.annotations, "path").and_then(Value::as_str) {
                svc.path = if p.starts_with('/') {
                    p.to_owned()
                } else {
                    format!("/{p}")
                };
            }
        }
        if let Some(ent) = find_entity_mut(&mut model, &ann.target) {
            ent.annotations.extend(ann.annotations.clone());
            for (fname, fanns) in &ann.field_annotations {
                if let Some(field) = ent
                    .fields
                    .iter_mut()
                    .find(|f| f.name.eq_ignore_ascii_case(fname))
                {
                    field.annotations.extend(fanns.clone());
                }
            }
        }
        // Also propagate annotations targeting Service.Entity or base Entity onto matching service projections
        for svc in model.services.values_mut() {
            for ent in &mut svc.entities {
                let svc_qualified = format!("{}.{}", svc.name, ent.short_name);
                let matches_target = svc_qualified.eq_ignore_ascii_case(&ann.target)
                    || ent.short_name.eq_ignore_ascii_case(&ann.target)
                    || ent
                        .projection_on
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case(&ann.target));
                if matches_target {
                    ent.annotations.extend(ann.annotations.clone());
                    for (fname, fanns) in &ann.field_annotations {
                        if let Some(field) = ent.fields.iter_mut().find(|f| f.name == *fname) {
                            field.annotations.extend(fanns.clone());
                        }
                    }
                }
            }
        }
    }

    (model, diagnostics)
}

fn resolve_view_entity_fields(ent: &mut CdsEntity, base_entities: &BTreeMap<String, CdsEntity>) {
    let Some(vd) = &mut ent.view_def else {
        return;
    };
    let lower_src = vd.source.to_ascii_lowercase();
    let short_src = vd
        .source
        .rsplit('.')
        .next()
        .unwrap_or(&vd.source)
        .to_ascii_lowercase();
    let base = base_entities.get(&vd.source).or_else(|| {
        base_entities.values().find(|b| {
            b.name.to_ascii_lowercase() == lower_src
                || b.short_name.to_ascii_lowercase() == short_src
        })
    });
    let Some(base) = base else {
        return;
    };
    vd.source = base.name.clone();

    let mut resolved_fields = Vec::new();
    if vd.select_all {
        for bf in &base.fields {
            if !vd
                .excluding
                .iter()
                .any(|ex| ex.eq_ignore_ascii_case(&bf.name))
            {
                resolved_fields.push(bf.clone());
            }
        }
    }

    for col in &vd.columns {
        let mut cf = CdsField {
            name: col.alias.clone(),
            is_key: col.is_key,
            type_name: infer_expr_cds_type(&col.expr),
            ..CdsField::default()
        };
        if let CdsExpr::Path(parts) = &col.expr {
            if parts.len() == 1
                && let Some(bf) = base
                    .fields
                    .iter()
                    .find(|f| f.name.eq_ignore_ascii_case(&parts[0]))
            {
                cf.type_name = bf.type_name.clone();
                cf.type_args = bf.type_args.clone();
                cf.is_key = cf.is_key || bf.is_key;
                cf.target = bf.target.clone();
                cf.is_many = bf.is_many;
            } else if parts.len() >= 2
                && let Some(assoc) = base
                    .fields
                    .iter()
                    .find(|f| f.name.eq_ignore_ascii_case(&parts[0]))
                && let Some(tgt_name) = &assoc.target
            {
                let tshort = tgt_name
                    .rsplit('.')
                    .next()
                    .unwrap_or(tgt_name)
                    .to_ascii_lowercase();
                if let Some(tgt_ent) = base_entities.get(tgt_name).or_else(|| {
                    base_entities
                        .values()
                        .find(|b| b.short_name.to_ascii_lowercase() == tshort)
                }) && let Some(tf) = tgt_ent
                    .fields
                    .iter()
                    .find(|f| f.name.eq_ignore_ascii_case(&parts[1]))
                {
                    cf.type_name = tf.type_name.clone();
                    cf.type_args = tf.type_args.clone();
                }
            }
        }
        if let Some(existing) = resolved_fields
            .iter_mut()
            .find(|f| f.name.eq_ignore_ascii_case(&cf.name))
        {
            *existing = cf;
        } else {
            resolved_fields.push(cf);
        }
    }

    for mf in &vd.mixin_fields {
        if !resolved_fields
            .iter()
            .any(|f| f.name.eq_ignore_ascii_case(&mf.name))
        {
            resolved_fields.push(mf.clone());
        }
    }

    if !resolved_fields.is_empty() {
        ent.fields = resolved_fields;
    }
}

fn push_custom_roles_from_value(
    val: &Value,
    seen_lower: &mut std::collections::BTreeSet<String>,
    out: &mut Vec<String>,
) {
    let mut push_one = |s: &str| {
        let trimmed = s.trim();
        let lower = trimmed.to_ascii_lowercase();
        if trimmed.is_empty()
            || trimmed == "*"
            || matches!(
                lower.as_str(),
                "authenticated-user"
                    | "any"
                    | "system-user"
                    | "internal-user"
                    | "identified-user"
            )
        {
            return;
        }
        if seen_lower.insert(lower) {
            out.push(trimmed.to_owned());
        }
    };
    match val {
        Value::String(s) => push_one(s),
        Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push_one(s);
                }
            }
        }
        _ => {}
    }
}

fn workspace_references_sap_common(cds_files: &[&WorkspaceFile], model: &CdsModel) -> bool {
    const COMMON_MARKERS: &[&str] = &[
        "@sap/cds-common-content",
        "sap.common.countries",
        "sap.common.currencies",
        "sap.common.languages",
    ];
    for file in cds_files {
        let lower = file.content.to_ascii_lowercase();
        if COMMON_MARKERS.iter().any(|m| lower.contains(m)) {
            return true;
        }
    }
    let has_code_list_field = |fields: &[CdsField]| -> bool {
        fields.iter().any(|f| {
            f.is_common_code_list()
                || f.target.as_deref().is_some_and(|t| {
                    let tl = t.to_ascii_lowercase();
                    tl.starts_with("sap.common.")
                })
        })
    };
    for ent in model.entities.values() {
        if has_code_list_field(&ent.fields) {
            return true;
        }
        if ent
            .projection_on
            .as_deref()
            .is_some_and(|p| p.to_ascii_lowercase().starts_with("sap.common."))
        {
            return true;
        }
    }
    for svc in model.services.values() {
        for ent in &svc.entities {
            if has_code_list_field(&ent.fields) {
                return true;
            }
            if ent
                .projection_on
                .as_deref()
                .is_some_and(|p| p.to_ascii_lowercase().starts_with("sap.common."))
            {
                return true;
            }
        }
    }
    false
}

fn register_common_entities(model: &mut CdsModel) {
    let common_defs = [
        (
            "sap.common.Countries",
            "Countries",
            vec![
                CdsField {
                    name: "code".to_owned(),
                    is_key: true,
                    type_name: "String".to_owned(),
                    type_args: vec!["3".to_owned()],
                    not_null: true,
                    ..CdsField::default()
                },
                CdsField {
                    name: "name".to_owned(),
                    type_name: "String".to_owned(),
                    type_args: vec!["255".to_owned()],
                    ..CdsField::default()
                },
                CdsField {
                    name: "descr".to_owned(),
                    type_name: "String".to_owned(),
                    type_args: vec!["1000".to_owned()],
                    ..CdsField::default()
                },
            ],
        ),
        (
            "sap.common.Currencies",
            "Currencies",
            vec![
                CdsField {
                    name: "code".to_owned(),
                    is_key: true,
                    type_name: "String".to_owned(),
                    type_args: vec!["3".to_owned()],
                    not_null: true,
                    ..CdsField::default()
                },
                CdsField {
                    name: "name".to_owned(),
                    type_name: "String".to_owned(),
                    type_args: vec!["255".to_owned()],
                    ..CdsField::default()
                },
                CdsField {
                    name: "descr".to_owned(),
                    type_name: "String".to_owned(),
                    type_args: vec!["1000".to_owned()],
                    ..CdsField::default()
                },
                CdsField {
                    name: "symbol".to_owned(),
                    type_name: "String".to_owned(),
                    type_args: vec!["5".to_owned()],
                    ..CdsField::default()
                },
            ],
        ),
        (
            "sap.common.Languages",
            "Languages",
            vec![
                CdsField {
                    name: "code".to_owned(),
                    is_key: true,
                    type_name: "String".to_owned(),
                    type_args: vec!["14".to_owned()],
                    not_null: true,
                    ..CdsField::default()
                },
                CdsField {
                    name: "name".to_owned(),
                    type_name: "String".to_owned(),
                    type_args: vec!["255".to_owned()],
                    ..CdsField::default()
                },
                CdsField {
                    name: "descr".to_owned(),
                    type_name: "String".to_owned(),
                    type_args: vec!["1000".to_owned()],
                    ..CdsField::default()
                },
            ],
        ),
    ];

    for (full_name, short_name, fields) in common_defs {
        model
            .entities
            .entry(full_name.to_owned())
            .or_insert_with(|| CdsEntity {
                name: full_name.to_owned(),
                short_name: short_name.to_owned(),
                namespace: Some("sap.common".to_owned()),
                fields,
                source_file: "@sap/cds/common".to_owned(),
                ..CdsEntity::default()
            });
    }
}

fn register_common_aspects(model: &mut CdsModel) {
    model.aspects.insert(
        "sap.common.CodeList".to_owned(),
        CdsAspect {
            name: "sap.common.CodeList".to_owned(),
            fields: vec![
                CdsField {
                    name: "name".to_owned(),
                    type_name: "String".to_owned(),
                    type_args: vec!["255".to_owned()],
                    ..CdsField::default()
                },
                CdsField {
                    name: "descr".to_owned(),
                    type_name: "String".to_owned(),
                    type_args: vec!["1000".to_owned()],
                    ..CdsField::default()
                },
            ],
            annotations: BTreeMap::new(),
        },
    );
    model.aspects.insert(
        "cuid".to_owned(),
        CdsAspect {
            name: "cuid".to_owned(),
            fields: vec![CdsField {
                name: "ID".to_owned(),
                is_key: true,
                type_name: "UUID".to_owned(),
                not_null: true,
                ..CdsField::default()
            }],
            annotations: BTreeMap::new(),
        },
    );
    model.aspects.insert(
        "managed".to_owned(),
        CdsAspect {
            name: "managed".to_owned(),
            fields: vec![
                CdsField {
                    name: "createdAt".to_owned(),
                    type_name: "Timestamp".to_owned(),
                    ..CdsField::default()
                },
                CdsField {
                    name: "createdBy".to_owned(),
                    type_name: "String".to_owned(),
                    type_args: vec!["255".to_owned()],
                    ..CdsField::default()
                },
                CdsField {
                    name: "modifiedAt".to_owned(),
                    type_name: "Timestamp".to_owned(),
                    ..CdsField::default()
                },
                CdsField {
                    name: "modifiedBy".to_owned(),
                    type_name: "String".to_owned(),
                    type_args: vec!["255".to_owned()],
                    ..CdsField::default()
                },
            ],
            annotations: BTreeMap::new(),
        },
    );
}

fn expand_entity_aspects(ent: &mut CdsEntity, aspects: &BTreeMap<String, CdsAspect>) {
    let mut prepended = Vec::new();
    let mut appended = Vec::new();
    for asp_ref in &ent.aspects {
        let short = asp_ref.rsplit('.').next().unwrap_or(asp_ref);
        let Some(asp) = aspects
            .get(asp_ref)
            .or_else(|| aspects.get(short))
            .or_else(|| {
                aspects.values().find(|a| {
                    a.name.eq_ignore_ascii_case(asp_ref)
                        || a.name
                            .rsplit('.')
                            .next()
                            .unwrap_or(&a.name)
                            .eq_ignore_ascii_case(short)
                })
            })
        else {
            continue;
        };
        for f in &asp.fields {
            if ent
                .fields
                .iter()
                .any(|ef| ef.name.eq_ignore_ascii_case(&f.name))
            {
                continue;
            }
            if f.is_key {
                prepended.push(f.clone());
            } else {
                appended.push(f.clone());
            }
        }
    }
    if !prepended.is_empty() {
        prepended.append(&mut ent.fields);
        ent.fields = prepended;
    }
    ent.fields.extend(appended);
}

fn find_entity_mut<'a>(model: &'a mut CdsModel, target: &str) -> Option<&'a mut CdsEntity> {
    if model.entities.contains_key(target) {
        return model.entities.get_mut(target);
    }
    let lower = target.to_ascii_lowercase();
    let short = target
        .rsplit('.')
        .next()
        .unwrap_or(target)
        .to_ascii_lowercase();
    model.entities.values_mut().find(|e| {
        e.name.to_ascii_lowercase() == lower || e.short_name.to_ascii_lowercase() == short
    })
}

fn find_service_mut<'a>(model: &'a mut CdsModel, target: &str) -> Option<&'a mut CdsService> {
    if model.services.contains_key(target) {
        return model.services.get_mut(target);
    }
    let lower = target.to_ascii_lowercase();
    model.services.values_mut().find(|s| {
        s.name.to_ascii_lowercase() == lower || s.short_name.to_ascii_lowercase() == lower
    })
}

// ---------------------------------------------------------------------------
// CAP 10 Clean-Core Linter
// ---------------------------------------------------------------------------

const REMOVED_CAP10_FLAGS: &[(&str, &str)] = &[
    (
        "service_level_restrictions",
        "Removed in CAP 10: service-level @restrict/@requires are now enforced unconditionally without compatibility flags.",
    ),
    (
        "compat_save_drafts",
        "Removed in CAP 10: modern draft handling is always enabled on SAP Business AI Platform.",
    ),
    (
        "compat_assert_not_null",
        "Removed in CAP 10: @assert.notNull / ASSERT_NOT_NULL semantics are standard in CAP 10.",
    ),
    (
        "calc_elements",
        "Removed in CAP 10: calculated elements are natively supported without the legacy calc_elements flag.",
    ),
];

/// Lint workspace files for CAP 10 removed flags, deprecated error codes,
/// deprecated CLI commands, and raw SQL queries, providing deterministic QuickFixes.
pub fn lint_cap_workspace(files: &[WorkspaceFile]) -> Vec<PlaygroundDiagnostic> {
    let mut diagnostics = Vec::new();

    for file in files {
        let lower_name = file.name.to_ascii_lowercase();
        let is_json = lower_name.ends_with(".json");
        let is_js = lower_name.ends_with(".js")
            || lower_name.ends_with(".mjs")
            || lower_name.ends_with(".ts");
        let is_cds = lower_name.ends_with(".cds");

        for (idx, line) in file.content.lines().enumerate() {
            let line_no = idx + 1;

            // 1. Removed CAP 10 config flags
            if is_json || is_js {
                for &(flag, reason) in REMOVED_CAP10_FLAGS {
                    if let Some(col_idx) = line.find(flag) {
                        let col = col_idx + 1;
                        let end_col = line.len() + 1;
                        diagnostics.push(PlaygroundDiagnostic {
                            code: "CAP10_REMOVED_FLAG".to_owned(),
                            severity: DiagnosticSeverity::Warning,
                            message: format!("Deprecated CAP 10 flag '{flag}': {reason}"),
                            file: file.name.clone(),
                            line: line_no,
                            column: col,
                            end_line: Some(line_no),
                            end_column: Some(col + flag.len()),
                            quick_fix: Some(QuickFix {
                                title: format!("Remove deprecated CAP 10 flag '{flag}'"),
                                edits: vec![TextEdit {
                                    file: file.name.clone(),
                                    start_line: line_no,
                                    start_col: 1,
                                    end_line: line_no,
                                    end_col,
                                    replacement: String::new(),
                                }],
                            }),
                        });
                    }
                }
            }

            // 2. Deprecated ASSERT_MANDATORY -> ASSERT_NOT_NULL
            if (is_js || is_cds || is_json)
                && let Some(col_idx) = line.find("ASSERT_MANDATORY")
            {
                let col = col_idx + 1;
                diagnostics.push(PlaygroundDiagnostic {
                    code: "CAP10_ASSERT_MANDATORY".to_owned(),
                    severity: DiagnosticSeverity::Warning,
                    message: "CAP 10 replaced error code 'ASSERT_MANDATORY' with 'ASSERT_NOT_NULL' for clean-core compliance on SAP Business AI Platform.".to_owned(),
                    file: file.name.clone(),
                    line: line_no,
                    column: col,
                    end_line: Some(line_no),
                    end_column: Some(col + "ASSERT_MANDATORY".len()),
                    quick_fix: Some(QuickFix {
                        title: "Replace 'ASSERT_MANDATORY' with 'ASSERT_NOT_NULL'".to_owned(),
                        edits: vec![TextEdit {
                            file: file.name.clone(),
                            start_line: line_no,
                            start_col: col,
                            end_line: line_no,
                            end_col: col + "ASSERT_MANDATORY".len(),
                            replacement: "ASSERT_NOT_NULL".to_owned(),
                        }],
                    }),
                });
            }

            // 3. Deprecated CLI commands (`cds serve --in-memory`, `cds run`)
            if let Some(col_idx) = line.find("cds serve --in-memory") {
                let col = col_idx + 1;
                diagnostics.push(PlaygroundDiagnostic {
                    code: "CAP10_DEPRECATED_CLI".to_owned(),
                    severity: DiagnosticSeverity::Warning,
                    message: "Deprecated CLI command 'cds serve --in-memory'. Use 'cds watch' for local development or 'cds serve' for production on SAP Business AI Platform.".to_owned(),
                    file: file.name.clone(),
                    line: line_no,
                    column: col,
                    end_line: Some(line_no),
                    end_column: Some(col + "cds serve --in-memory".len()),
                    quick_fix: Some(QuickFix {
                        title: "Replace 'cds serve --in-memory' with 'cds watch'".to_owned(),
                        edits: vec![TextEdit {
                            file: file.name.clone(),
                            start_line: line_no,
                            start_col: col,
                            end_line: line_no,
                            end_col: col + "cds serve --in-memory".len(),
                            replacement: "cds watch".to_owned(),
                        }],
                    }),
                });
            }
            if let Some(col_idx) = find_word_sequence(line, "cds run") {
                let col = col_idx + 1;
                diagnostics.push(PlaygroundDiagnostic {
                    code: "CAP10_DEPRECATED_CLI".to_owned(),
                    severity: DiagnosticSeverity::Warning,
                    message: "Deprecated CLI command 'cds run'. Use 'cds watch' for local CAP development on SAP Business AI Platform.".to_owned(),
                    file: file.name.clone(),
                    line: line_no,
                    column: col,
                    end_line: Some(line_no),
                    end_column: Some(col + "cds run".len()),
                    quick_fix: Some(QuickFix {
                        title: "Replace 'cds run' with 'cds watch'".to_owned(),
                        edits: vec![TextEdit {
                            file: file.name.clone(),
                            start_line: line_no,
                            start_col: col,
                            end_line: line_no,
                            end_col: col + "cds run".len(),
                            replacement: "cds watch".to_owned(),
                        }],
                    }),
                });
            }

            // 4. Raw SQL via `db.run('SELECT ...')`
            if is_js && let Some((col_idx, span_len, suggested_cql)) = detect_raw_sql_call(line) {
                let col = col_idx + 1;
                diagnostics.push(PlaygroundDiagnostic {
                    code: "CAP10_RAW_SQL".to_owned(),
                    severity: DiagnosticSeverity::Warning,
                    message: "Avoid raw SQL in CAP handlers. Use CQL (`SELECT.from(...)`) for database-agnostic clean-core portability on SAP Business AI Platform.".to_owned(),
                    file: file.name.clone(),
                    line: line_no,
                    column: col,
                    end_line: Some(line_no),
                    end_column: Some(col + span_len),
                    quick_fix: Some(QuickFix {
                        title: format!("Replace raw SQL with `{suggested_cql}`"),
                        edits: vec![TextEdit {
                            file: file.name.clone(),
                            start_line: line_no,
                            start_col: col,
                            end_line: line_no,
                            end_col: col + span_len,
                            replacement: suggested_cql,
                        }],
                    }),
                });
            }
        }
    }

    diagnostics
}

fn find_word_sequence(line: &str, needle: &str) -> Option<usize> {
    let idx = line.find(needle)?;
    let before_ok = idx == 0 || !line.as_bytes()[idx - 1].is_ascii_alphanumeric();
    let end = idx + needle.len();
    let after_ok = end >= line.len() || !line.as_bytes()[end].is_ascii_alphanumeric();
    if before_ok && after_ok {
        Some(idx)
    } else {
        None
    }
}

fn detect_raw_sql_call(line: &str) -> Option<(usize, usize, String)> {
    let start = line.find("db.run(")?;
    let after_open = &line[start + "db.run(".len()..];
    let trimmed = after_open.trim_start();
    let quote = trimmed.as_bytes().first().copied()?;
    if !matches!(quote, b'\'' | b'"' | b'`') {
        return None;
    }
    let sql_start = &trimmed[1..];
    let end_quote = sql_start.find(quote as char)?;
    let sql = sql_start[..end_quote].trim();
    let upper = sql.to_ascii_uppercase();
    if !upper.starts_with("SELECT ") {
        return None;
    }
    let close_paren = line[start..].find(')')?;
    let entity = upper
        .find(" FROM ")
        .and_then(|pos| sql[pos + 6..].split_whitespace().next())
        .map(|s| s.trim_matches(|c| c == '"' || c == '\'' || c == ';'))
        .unwrap_or("Entity");
    let short_entity = entity.rsplit('.').next().unwrap_or(entity);
    Some((
        start,
        close_paren + 1,
        format!("SELECT.from({short_entity})"),
    ))
}
