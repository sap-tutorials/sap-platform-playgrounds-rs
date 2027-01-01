//! Pure-Rust SAP HANA Cloud Knowledge Graph Engine (in-memory RDF Triple Store + SPARQL 1.1).
//!
//! Supports `PREFIX`, `INSERT DATA`, `DELETE DATA`, `SELECT [DISTINCT]`, `CONSTRUCT`,
//! `GRAPH`, `OPTIONAL`, `FILTER`, `ORDER BY`, `LIMIT`, and `OFFSET` with zero unsafe code
//! and zero external/OS dependencies for deterministic `wasm32-unknown-unknown` execution.

use crate::hana_sql::SqlValue;
use sap_playground_core::MAX_DB_TABLE_ROWS;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
const SAP_NS: &str = "http://sap.example/ns#";
const XSD_NS: &str = "http://www.w3.org/2001/XMLSchema#";

#[derive(Debug, Clone, PartialEq)]
pub enum RdfTerm {
    Iri(String),
    Literal {
        value: String,
        datatype: Option<String>,
        lang: Option<String>,
    },
    Int(i64),
    Float(f64),
    Bool(bool),
}

impl RdfTerm {
    pub fn iri(s: impl Into<String>) -> Self {
        RdfTerm::Iri(s.into())
    }

    pub fn lit(s: impl Into<String>) -> Self {
        RdfTerm::Literal {
            value: s.into(),
            datatype: None,
            lang: None,
        }
    }

    pub fn as_str_value(&self) -> String {
        match self {
            RdfTerm::Iri(s) => s.clone(),
            RdfTerm::Literal { value, .. } => value.clone(),
            RdfTerm::Int(i) => i.to_string(),
            RdfTerm::Float(f) => format!("{f}"),
            RdfTerm::Bool(b) => b.to_string(),
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            RdfTerm::Int(i) => Some(*i as f64),
            RdfTerm::Float(f) => Some(*f),
            RdfTerm::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            RdfTerm::Literal { value, .. } => value.trim().parse::<f64>().ok(),
            RdfTerm::Iri(_) => None,
        }
    }

    pub fn is_truthy(&self) -> bool {
        match self {
            RdfTerm::Bool(b) => *b,
            RdfTerm::Int(i) => *i != 0,
            RdfTerm::Float(f) => *f != 0.0 && !f.is_nan(),
            RdfTerm::Literal { value, .. } => !value.is_empty(),
            RdfTerm::Iri(s) => !s.is_empty(),
        }
    }

    pub fn to_sql_value(&self) -> SqlValue {
        match self {
            RdfTerm::Iri(s) => SqlValue::Str(s.clone()),
            RdfTerm::Literal { value, .. } => SqlValue::Str(value.clone()),
            RdfTerm::Int(i) => SqlValue::Int(*i),
            RdfTerm::Float(f) => SqlValue::Float(*f),
            RdfTerm::Bool(b) => SqlValue::Bool(*b),
        }
    }

    pub fn to_ntriples(&self) -> String {
        match self {
            RdfTerm::Iri(s) => format!("<{s}>"),
            RdfTerm::Literal {
                value,
                datatype,
                lang,
            } => {
                let esc = value
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n");
                if let Some(l) = lang {
                    format!("\"{esc}\"@{l}")
                } else if let Some(dt) = datatype {
                    format!("\"{esc}\"^^<{dt}>")
                } else {
                    format!("\"{esc}\"")
                }
            }
            RdfTerm::Int(i) => format!("\"{i}\"^^<{XSD_NS}integer>"),
            RdfTerm::Float(f) => format!("\"{f}\"^^<{XSD_NS}double>"),
            RdfTerm::Bool(b) => format!("\"{b}\"^^<{XSD_NS}boolean>"),
        }
    }

    pub fn term_eq(&self, other: &RdfTerm) -> bool {
        match (self, other) {
            (RdfTerm::Iri(a), RdfTerm::Iri(b)) => a == b,
            (RdfTerm::Bool(a), RdfTerm::Bool(b)) => a == b,
            (RdfTerm::Int(a), RdfTerm::Int(b)) => a == b,
            (RdfTerm::Float(a), RdfTerm::Float(b)) => a == b,
            (RdfTerm::Int(a), RdfTerm::Float(b)) => (*a as f64) == *b,
            (RdfTerm::Float(a), RdfTerm::Int(b)) => *a == (*b as f64),
            (
                RdfTerm::Literal {
                    value: a, lang: la, ..
                },
                RdfTerm::Literal {
                    value: b, lang: lb, ..
                },
            ) => a == b && (la.is_none() || lb.is_none() || la == lb),
            (RdfTerm::Literal { value, .. }, RdfTerm::Iri(iri))
            | (RdfTerm::Iri(iri), RdfTerm::Literal { value, .. }) => value == iri,
            _ => false,
        }
    }

    pub fn term_cmp(&self, other: &RdfTerm) -> Ordering {
        if let (Some(a), Some(b)) = (self.as_f64(), other.as_f64())
            && !matches!(self, RdfTerm::Literal { .. })
            && !matches!(other, RdfTerm::Literal { .. })
        {
            return a.partial_cmp(&b).unwrap_or(Ordering::Equal);
        }
        self.as_str_value().cmp(&other.as_str_value())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RdfTriple {
    pub subject: RdfTerm,
    pub predicate: RdfTerm,
    pub object: RdfTerm,
    pub graph: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SparqlResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<SqlValue>>,
    pub affected: i64,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub struct KnowledgeGraph {
    triples: Vec<RdfTriple>,
    default_prefixes: BTreeMap<String, String>,
}

impl Default for KnowledgeGraph {
    fn default() -> Self {
        Self::new_seeded()
    }
}

impl KnowledgeGraph {
    pub fn new_seeded() -> Self {
        let mut default_prefixes = BTreeMap::new();
        default_prefixes.insert("sap".to_owned(), SAP_NS.to_owned());
        default_prefixes.insert(
            "rdf".to_owned(),
            "http://www.w3.org/1999/02/22-rdf-syntax-ns#".to_owned(),
        );
        default_prefixes.insert(
            "rdfs".to_owned(),
            "http://www.w3.org/2000/01/rdf-schema#".to_owned(),
        );
        default_prefixes.insert("xsd".to_owned(), XSD_NS.to_owned());
        default_prefixes.insert("dmo".to_owned(), "http://sap.example/dmo/".to_owned());

        let mut kg = Self {
            triples: Vec::new(),
            default_prefixes,
        };
        kg.seed_educational_graph();
        kg
    }

    fn seed_educational_graph(&mut self) {
        let sap = |local: &str| RdfTerm::iri(format!("{SAP_NS}{local}"));
        let rdf_type = RdfTerm::iri(RDF_TYPE);

        let seed_triples = vec![
            // Bookshop entities
            (
                RdfTerm::iri("http://sap.example/book/201"),
                rdf_type.clone(),
                sap("Book"),
            ),
            (
                RdfTerm::iri("http://sap.example/book/201"),
                sap("title"),
                RdfTerm::lit("Wuthering Heights"),
            ),
            (
                RdfTerm::iri("http://sap.example/book/201"),
                sap("authoredBy"),
                RdfTerm::iri("http://sap.example/author/101"),
            ),
            (
                RdfTerm::iri("http://sap.example/book/201"),
                sap("price"),
                RdfTerm::Float(11.11),
            ),
            (
                RdfTerm::iri("http://sap.example/book/201"),
                sap("stock"),
                RdfTerm::Int(12),
            ),
            (
                RdfTerm::iri("http://sap.example/book/201"),
                sap("usesService"),
                RdfTerm::iri("http://sap.example/service/cap"),
            ),
            (
                RdfTerm::iri("http://sap.example/book/207"),
                rdf_type.clone(),
                sap("Book"),
            ),
            (
                RdfTerm::iri("http://sap.example/book/207"),
                sap("title"),
                RdfTerm::lit("Jane Eyre"),
            ),
            (
                RdfTerm::iri("http://sap.example/book/207"),
                sap("authoredBy"),
                RdfTerm::iri("http://sap.example/author/107"),
            ),
            (
                RdfTerm::iri("http://sap.example/book/207"),
                sap("price"),
                RdfTerm::Float(12.34),
            ),
            (
                RdfTerm::iri("http://sap.example/book/207"),
                sap("stock"),
                RdfTerm::Int(11),
            ),
            (
                RdfTerm::iri("http://sap.example/book/251"),
                rdf_type.clone(),
                sap("Book"),
            ),
            (
                RdfTerm::iri("http://sap.example/book/251"),
                sap("title"),
                RdfTerm::lit("The Raven"),
            ),
            (
                RdfTerm::iri("http://sap.example/book/251"),
                sap("authoredBy"),
                RdfTerm::iri("http://sap.example/author/150"),
            ),
            (
                RdfTerm::iri("http://sap.example/book/251"),
                sap("price"),
                RdfTerm::Float(13.13),
            ),
            (
                RdfTerm::iri("http://sap.example/book/251"),
                sap("stock"),
                RdfTerm::Int(333),
            ),
            (
                RdfTerm::iri("http://sap.example/author/101"),
                rdf_type.clone(),
                sap("Author"),
            ),
            (
                RdfTerm::iri("http://sap.example/author/101"),
                sap("name"),
                RdfTerm::lit("Emily Bronte"),
            ),
            (
                RdfTerm::iri("http://sap.example/author/101"),
                sap("country"),
                RdfTerm::lit("GB"),
            ),
            (
                RdfTerm::iri("http://sap.example/author/107"),
                rdf_type.clone(),
                sap("Author"),
            ),
            (
                RdfTerm::iri("http://sap.example/author/107"),
                sap("name"),
                RdfTerm::lit("Charlotte Bronte"),
            ),
            (
                RdfTerm::iri("http://sap.example/author/107"),
                sap("country"),
                RdfTerm::lit("GB"),
            ),
            (
                RdfTerm::iri("http://sap.example/author/150"),
                rdf_type.clone(),
                sap("Author"),
            ),
            (
                RdfTerm::iri("http://sap.example/author/150"),
                sap("name"),
                RdfTerm::lit("Edgar Allan Poe"),
            ),
            (
                RdfTerm::iri("http://sap.example/author/150"),
                sap("country"),
                RdfTerm::lit("US"),
            ),
            // SAP Business AI Platform services
            (
                RdfTerm::iri("http://sap.example/service/hana-cloud"),
                rdf_type.clone(),
                sap("PlatformService"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/hana-cloud"),
                sap("name"),
                RdfTerm::lit("SAP HANA Cloud"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/hana-cloud"),
                sap("category"),
                RdfTerm::lit("Database"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/hana-cloud"),
                sap("capability"),
                RdfTerm::lit("Knowledge Graph Engine"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/hana-cloud"),
                sap("capability"),
                RdfTerm::lit("Vector Engine"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/ai-core"),
                rdf_type.clone(),
                sap("PlatformService"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/ai-core"),
                sap("name"),
                RdfTerm::lit("SAP AI Core"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/ai-core"),
                sap("category"),
                RdfTerm::lit("AI"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/ai-core"),
                sap("usesService"),
                RdfTerm::iri("http://sap.example/service/genai-hub"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/genai-hub"),
                rdf_type.clone(),
                sap("PlatformService"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/genai-hub"),
                sap("name"),
                RdfTerm::lit("SAP Generative AI Hub"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/genai-hub"),
                sap("category"),
                RdfTerm::lit("AI"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/genai-hub"),
                sap("usesService"),
                RdfTerm::iri("http://sap.example/service/hana-cloud"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/cap"),
                rdf_type.clone(),
                sap("PlatformService"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/cap"),
                sap("name"),
                RdfTerm::lit("SAP Cloud Application Programming Model"),
            ),
            (
                RdfTerm::iri("http://sap.example/service/cap"),
                sap("usesService"),
                RdfTerm::iri("http://sap.example/service/hana-cloud"),
            ),
            // /DMO/ Flight entities
            (
                RdfTerm::iri("http://sap.example/dmo/carrier/LH"),
                rdf_type.clone(),
                sap("Carrier"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/carrier/LH"),
                sap("carrierId"),
                RdfTerm::lit("LH"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/carrier/LH"),
                sap("name"),
                RdfTerm::lit("Lufthansa"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/carrier/SQ"),
                rdf_type.clone(),
                sap("Carrier"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/carrier/SQ"),
                sap("carrierId"),
                RdfTerm::lit("SQ"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/carrier/SQ"),
                sap("name"),
                RdfTerm::lit("Singapore Airlines"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/flight/LH-0400"),
                rdf_type.clone(),
                sap("Flight"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/flight/LH-0400"),
                sap("carrier"),
                RdfTerm::iri("http://sap.example/dmo/carrier/LH"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/flight/LH-0400"),
                sap("connectionId"),
                RdfTerm::lit("0400"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/flight/LH-0400"),
                sap("price"),
                RdfTerm::Float(680.0),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/flight/LH-0402"),
                rdf_type.clone(),
                sap("Flight"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/flight/LH-0402"),
                sap("carrier"),
                RdfTerm::iri("http://sap.example/dmo/carrier/LH"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/flight/LH-0402"),
                sap("connectionId"),
                RdfTerm::lit("0402"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/flight/LH-0402"),
                sap("price"),
                RdfTerm::Float(745.0),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/flight/SQ-0012"),
                rdf_type,
                sap("Flight"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/flight/SQ-0012"),
                sap("carrier"),
                RdfTerm::iri("http://sap.example/dmo/carrier/SQ"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/flight/SQ-0012"),
                sap("connectionId"),
                RdfTerm::lit("0012"),
            ),
            (
                RdfTerm::iri("http://sap.example/dmo/flight/SQ-0012"),
                sap("price"),
                RdfTerm::Float(1240.0),
            ),
        ];

        for (subject, predicate, object) in seed_triples {
            self.triples.push(RdfTriple {
                subject,
                predicate,
                object,
                graph: None,
            });
        }
    }

    pub fn triples(&self) -> &[RdfTriple] {
        &self.triples
    }

    pub fn len(&self) -> usize {
        self.triples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.triples.is_empty()
    }

    pub fn execute(&mut self, sparql: &str) -> Result<SparqlResult, String> {
        let tokens = lex_sparql(sparql)?;
        let mut parser = SparqlParser::new(tokens, self.default_prefixes.clone());
        let stmt = parser.parse_query()?;
        match stmt {
            SparqlStmt::InsertData(triples) => self.exec_insert_data(triples),
            SparqlStmt::DeleteData(triples) => self.exec_delete_data(triples),
            SparqlStmt::Select(sel) => self.exec_select(sel),
            SparqlStmt::Construct(con) => self.exec_construct(con),
        }
    }

    fn exec_insert_data(&mut self, triples: Vec<RdfTriple>) -> Result<SparqlResult, String> {
        let mut inserted = 0i64;
        for t in triples {
            if self.triples.len() >= MAX_DB_TABLE_ROWS {
                return Err(format!(
                    "SANDBOX_DB_LIMIT: SAP HANA Cloud Knowledge Graph Engine exceeded {MAX_DB_TABLE_ROWS} triples"
                ));
            }
            if !self.triples.iter().any(|existing| {
                existing.subject.term_eq(&t.subject)
                    && existing.predicate.term_eq(&t.predicate)
                    && existing.object.term_eq(&t.object)
                    && existing.graph == t.graph
            }) {
                self.triples.push(t);
                inserted += 1;
            }
        }
        let summary = format!("Inserted {inserted} RDF triple(s)");
        Ok(SparqlResult {
            columns: vec!["RESPONSE".to_owned(), "METADATA".to_owned()],
            rows: vec![vec![
                SqlValue::Str(summary.clone()),
                SqlValue::Str("application/sparql-results+json".to_owned()),
            ]],
            affected: inserted,
            summary,
        })
    }

    fn exec_delete_data(&mut self, triples: Vec<RdfTriple>) -> Result<SparqlResult, String> {
        let before = self.triples.len();
        self.triples.retain(|existing| {
            !triples.iter().any(|target| {
                existing.subject.term_eq(&target.subject)
                    && existing.predicate.term_eq(&target.predicate)
                    && existing.object.term_eq(&target.object)
                    && (target.graph.is_none() || existing.graph == target.graph)
            })
        });
        let deleted = (before - self.triples.len()) as i64;
        let summary = format!("Deleted {deleted} RDF triple(s)");
        Ok(SparqlResult {
            columns: vec!["RESPONSE".to_owned(), "METADATA".to_owned()],
            rows: vec![vec![
                SqlValue::Str(summary.clone()),
                SqlValue::Str("application/sparql-results+json".to_owned()),
            ]],
            affected: deleted,
            summary,
        })
    }

    fn exec_select(&self, sel: SparqlSelect) -> Result<SparqlResult, String> {
        let mut bindings = self.eval_group(&sel.where_patterns, vec![BTreeMap::new()], None)?;

        // ORDER BY
        if !sel.order_by.is_empty() {
            bindings.sort_by(|a, b| {
                for ob in &sel.order_by {
                    let va = eval_filter_expr(&ob.expr, a);
                    let vb = eval_filter_expr(&ob.expr, b);
                    let ord = match (va, vb) {
                        (None, None) => Ordering::Equal,
                        (None, Some(_)) => Ordering::Less,
                        (Some(_), None) => Ordering::Greater,
                        (Some(ta), Some(tb)) => ta.term_cmp(&tb),
                    };
                    if ord != Ordering::Equal {
                        return if ob.desc { ord.reverse() } else { ord };
                    }
                }
                Ordering::Equal
            });
        }

        let columns: Vec<String> = if sel.wildcard {
            collect_vars_from_group(&sel.where_patterns)
        } else {
            sel.vars.clone()
        };

        let mut rows: Vec<Vec<SqlValue>> = Vec::with_capacity(bindings.len());
        for b in &bindings {
            let row: Vec<SqlValue> = columns
                .iter()
                .map(|var| {
                    b.get(var)
                        .map(RdfTerm::to_sql_value)
                        .unwrap_or(SqlValue::Null)
                })
                .collect();
            if sel.distinct && rows.iter().any(|existing| existing == &row) {
                continue;
            }
            rows.push(row);
        }

        if let Some(offset) = sel.offset {
            if offset >= rows.len() {
                rows.clear();
            } else {
                rows = rows.split_off(offset);
            }
        }
        if let Some(limit) = sel.limit {
            rows.truncate(limit);
        }

        let affected = rows.len() as i64;
        let summary = format!("Returned {affected} SPARQL row(s)");
        Ok(SparqlResult {
            columns,
            rows,
            affected,
            summary,
        })
    }

    fn exec_construct(&self, con: SparqlConstruct) -> Result<SparqlResult, String> {
        let bindings = self.eval_group(&con.where_patterns, vec![BTreeMap::new()], None)?;
        let mut out_triples: Vec<(RdfTerm, RdfTerm, RdfTerm)> = Vec::new();
        for b in &bindings {
            for (sp, pp, op) in &con.template {
                if let (Some(s), Some(p), Some(o)) = (
                    instantiate_pattern(sp, b),
                    instantiate_pattern(pp, b),
                    instantiate_pattern(op, b),
                ) && !out_triples
                    .iter()
                    .any(|(es, ep, eo)| es.term_eq(&s) && ep.term_eq(&p) && eo.term_eq(&o))
                {
                    out_triples.push((s, p, o));
                }
            }
        }
        let summary = out_triples
            .iter()
            .map(|(s, p, o)| {
                format!(
                    "{} {} {} .",
                    s.to_ntriples(),
                    p.to_ntriples(),
                    o.to_ntriples()
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let rows: Vec<Vec<SqlValue>> = out_triples
            .iter()
            .map(|(s, p, o)| vec![s.to_sql_value(), p.to_sql_value(), o.to_sql_value()])
            .collect();
        let affected = rows.len() as i64;
        Ok(SparqlResult {
            columns: vec![
                "subject".to_owned(),
                "predicate".to_owned(),
                "object".to_owned(),
            ],
            rows,
            affected,
            summary,
        })
    }

    fn eval_group(
        &self,
        patterns: &[GraphPattern],
        initial: Vec<BTreeMap<String, RdfTerm>>,
        active_graph: Option<&TermPattern>,
    ) -> Result<Vec<BTreeMap<String, RdfTerm>>, String> {
        // SPARQL 1.1 BGP algebra: evaluate positive patterns first, then OPTIONALs, then FILTERs
        let mut current = initial;
        let mut optionals: Vec<&[GraphPattern]> = Vec::new();
        let mut filters: Vec<&FilterExpr> = Vec::new();

        for pat in patterns {
            match pat {
                GraphPattern::Triple(s, p, o) => {
                    current = self.match_triple_pattern(s, p, o, active_graph, current);
                }
                GraphPattern::Graph(g_pat, sub) => {
                    current = self.eval_group(sub, current, Some(g_pat))?;
                }
                GraphPattern::Union(left, right) => {
                    let mut l = self.eval_group(left, current.clone(), active_graph)?;
                    let r = self.eval_group(right, current, active_graph)?;
                    l.extend(r);
                    current = l;
                }
                GraphPattern::Optional(sub) => optionals.push(sub.as_slice()),
                GraphPattern::Filter(expr) => filters.push(expr),
            }
        }

        for opt_sub in optionals {
            let mut next = Vec::with_capacity(current.len());
            for binding in current {
                let matched = self.eval_group(opt_sub, vec![binding.clone()], active_graph)?;
                if matched.is_empty() {
                    next.push(binding);
                } else {
                    next.extend(matched);
                }
            }
            current = next;
        }

        for fexpr in filters {
            current.retain(|b| {
                eval_filter_expr(fexpr, b)
                    .map(|t| t.is_truthy())
                    .unwrap_or(false)
            });
        }

        Ok(current)
    }

    fn match_triple_pattern(
        &self,
        sp: &TermPattern,
        pp: &TermPattern,
        op: &TermPattern,
        graph_pat: Option<&TermPattern>,
        bindings: Vec<BTreeMap<String, RdfTerm>>,
    ) -> Vec<BTreeMap<String, RdfTerm>> {
        let mut out = Vec::new();
        for b in bindings {
            for t in &self.triples {
                let mut candidate = b.clone();
                if let Some(gp) = graph_pat {
                    let Some(g_iri) = &t.graph else {
                        continue;
                    };
                    if !unify_term(gp, &RdfTerm::Iri(g_iri.clone()), &mut candidate) {
                        continue;
                    }
                }
                if unify_term(sp, &t.subject, &mut candidate)
                    && unify_term(pp, &t.predicate, &mut candidate)
                    && unify_term(op, &t.object, &mut candidate)
                {
                    out.push(candidate);
                }
            }
        }
        out
    }
}

fn unify_term(
    pat: &TermPattern,
    actual: &RdfTerm,
    binding: &mut BTreeMap<String, RdfTerm>,
) -> bool {
    match pat {
        TermPattern::Var(name) => {
            if let Some(existing) = binding.get(name) {
                existing.term_eq(actual)
            } else {
                binding.insert(name.clone(), actual.clone());
                true
            }
        }
        TermPattern::Term(expected) => expected.term_eq(actual),
    }
}

fn instantiate_pattern(pat: &TermPattern, binding: &BTreeMap<String, RdfTerm>) -> Option<RdfTerm> {
    match pat {
        TermPattern::Var(name) => binding.get(name).cloned(),
        TermPattern::Term(t) => Some(t.clone()),
    }
}

fn collect_vars_from_group(patterns: &[GraphPattern]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut ordered = Vec::new();
    fn visit_pat(pat: &TermPattern, seen: &mut BTreeSet<String>, ordered: &mut Vec<String>) {
        if let TermPattern::Var(v) = pat
            && seen.insert(v.clone())
        {
            ordered.push(v.clone());
        }
    }
    fn walk(patterns: &[GraphPattern], seen: &mut BTreeSet<String>, ordered: &mut Vec<String>) {
        for p in patterns {
            match p {
                GraphPattern::Triple(s, pred, o) => {
                    visit_pat(s, seen, ordered);
                    visit_pat(pred, seen, ordered);
                    visit_pat(o, seen, ordered);
                }
                GraphPattern::Graph(g, sub) => {
                    visit_pat(g, seen, ordered);
                    walk(sub, seen, ordered);
                }
                GraphPattern::Optional(sub) => walk(sub, seen, ordered),
                GraphPattern::Union(l, r) => {
                    walk(l, seen, ordered);
                    walk(r, seen, ordered);
                }
                GraphPattern::Filter(_) => {}
            }
        }
    }
    walk(patterns, &mut seen, &mut ordered);
    ordered
}

// ==================== Filter Evaluator ====================

fn eval_filter_expr(expr: &FilterExpr, binding: &BTreeMap<String, RdfTerm>) -> Option<RdfTerm> {
    match expr {
        FilterExpr::Var(name) => binding.get(name).cloned(),
        FilterExpr::Term(t) => Some(t.clone()),
        FilterExpr::Not(inner) => {
            let v = eval_filter_expr(inner, binding)?.is_truthy();
            Some(RdfTerm::Bool(!v))
        }
        FilterExpr::Neg(inner) => {
            let v = eval_filter_expr(inner, binding)?;
            match v {
                RdfTerm::Int(i) => Some(RdfTerm::Int(-i)),
                RdfTerm::Float(f) => Some(RdfTerm::Float(-f)),
                _ => None,
            }
        }
        FilterExpr::Binary { left, op, right } => match op {
            FilterBinOp::And => {
                let l = eval_filter_expr(left, binding)
                    .map(|t| t.is_truthy())
                    .unwrap_or(false);
                if !l {
                    return Some(RdfTerm::Bool(false));
                }
                let r = eval_filter_expr(right, binding)
                    .map(|t| t.is_truthy())
                    .unwrap_or(false);
                Some(RdfTerm::Bool(r))
            }
            FilterBinOp::Or => {
                let l = eval_filter_expr(left, binding)
                    .map(|t| t.is_truthy())
                    .unwrap_or(false);
                if l {
                    return Some(RdfTerm::Bool(true));
                }
                let r = eval_filter_expr(right, binding)
                    .map(|t| t.is_truthy())
                    .unwrap_or(false);
                Some(RdfTerm::Bool(r))
            }
            _ => {
                let l = eval_filter_expr(left, binding)?;
                let r = eval_filter_expr(right, binding)?;
                match op {
                    FilterBinOp::Eq => Some(RdfTerm::Bool(l.term_eq(&r))),
                    FilterBinOp::NotEq => Some(RdfTerm::Bool(!l.term_eq(&r))),
                    FilterBinOp::Lt => Some(RdfTerm::Bool(l.term_cmp(&r) == Ordering::Less)),
                    FilterBinOp::LtEq => Some(RdfTerm::Bool(l.term_cmp(&r) != Ordering::Greater)),
                    FilterBinOp::Gt => Some(RdfTerm::Bool(l.term_cmp(&r) == Ordering::Greater)),
                    FilterBinOp::GtEq => Some(RdfTerm::Bool(l.term_cmp(&r) != Ordering::Less)),
                    FilterBinOp::Add => Some(RdfTerm::Float(l.as_f64()? + r.as_f64()?)),
                    FilterBinOp::Sub => Some(RdfTerm::Float(l.as_f64()? - r.as_f64()?)),
                    FilterBinOp::Mul => Some(RdfTerm::Float(l.as_f64()? * r.as_f64()?)),
                    FilterBinOp::Div => {
                        let d = r.as_f64()?;
                        if d == 0.0 {
                            None
                        } else {
                            Some(RdfTerm::Float(l.as_f64()? / d))
                        }
                    }
                    FilterBinOp::And | FilterBinOp::Or => unreachable!(),
                }
            }
        },
        FilterExpr::Func { name, args } => {
            let uname = name.to_ascii_uppercase();
            match uname.as_str() {
                "BOUND" => {
                    let is_bound = match args.first() {
                        Some(FilterExpr::Var(v)) => binding.contains_key(v),
                        _ => false,
                    };
                    Some(RdfTerm::Bool(is_bound))
                }
                "CONTAINS" => {
                    let hay = eval_filter_expr(args.first()?, binding)?.as_str_value();
                    let needle = eval_filter_expr(args.get(1)?, binding)?.as_str_value();
                    Some(RdfTerm::Bool(hay.contains(&needle)))
                }
                "STRSTARTS" => {
                    let hay = eval_filter_expr(args.first()?, binding)?.as_str_value();
                    let pref = eval_filter_expr(args.get(1)?, binding)?.as_str_value();
                    Some(RdfTerm::Bool(hay.starts_with(&pref)))
                }
                "STRENDS" => {
                    let hay = eval_filter_expr(args.first()?, binding)?.as_str_value();
                    let suf = eval_filter_expr(args.get(1)?, binding)?.as_str_value();
                    Some(RdfTerm::Bool(hay.ends_with(&suf)))
                }
                "REGEX" => {
                    let hay = eval_filter_expr(args.first()?, binding)?.as_str_value();
                    let pat = eval_filter_expr(args.get(1)?, binding)?.as_str_value();
                    let flags = args
                        .get(2)
                        .and_then(|e| eval_filter_expr(e, binding))
                        .map(|t| t.as_str_value())
                        .unwrap_or_default();
                    let pattern = if flags.contains('i') {
                        format!("(?i){pat}")
                    } else {
                        pat
                    };
                    let ok = regex::Regex::new(&pattern)
                        .map(|re| re.is_match(&hay))
                        .unwrap_or(false);
                    Some(RdfTerm::Bool(ok))
                }
                "STR" => Some(RdfTerm::lit(
                    eval_filter_expr(args.first()?, binding)?.as_str_value(),
                )),
                "LCASE" => Some(RdfTerm::lit(
                    eval_filter_expr(args.first()?, binding)?
                        .as_str_value()
                        .to_lowercase(),
                )),
                "UCASE" => Some(RdfTerm::lit(
                    eval_filter_expr(args.first()?, binding)?
                        .as_str_value()
                        .to_uppercase(),
                )),
                "STRLEN" => Some(RdfTerm::Int(
                    eval_filter_expr(args.first()?, binding)?
                        .as_str_value()
                        .chars()
                        .count() as i64,
                )),
                "LANG" => {
                    let term = eval_filter_expr(args.first()?, binding)?;
                    let lang = match term {
                        RdfTerm::Literal { lang: Some(l), .. } => l,
                        _ => String::new(),
                    };
                    Some(RdfTerm::lit(lang))
                }
                "ISIRI" | "ISURI" => Some(RdfTerm::Bool(matches!(
                    eval_filter_expr(args.first()?, binding)?,
                    RdfTerm::Iri(_)
                ))),
                "ISLITERAL" => Some(RdfTerm::Bool(!matches!(
                    eval_filter_expr(args.first()?, binding)?,
                    RdfTerm::Iri(_)
                ))),
                _ => None,
            }
        }
    }
}

// ==================== SPARQL 1.1 AST ====================

#[derive(Debug, Clone)]
enum SparqlStmt {
    InsertData(Vec<RdfTriple>),
    DeleteData(Vec<RdfTriple>),
    Select(SparqlSelect),
    Construct(SparqlConstruct),
}

#[derive(Debug, Clone)]
struct SparqlSelect {
    distinct: bool,
    wildcard: bool,
    vars: Vec<String>,
    where_patterns: Vec<GraphPattern>,
    order_by: Vec<SparqlOrderBy>,
    limit: Option<usize>,
    offset: Option<usize>,
}

#[derive(Debug, Clone)]
struct SparqlConstruct {
    template: Vec<(TermPattern, TermPattern, TermPattern)>,
    where_patterns: Vec<GraphPattern>,
}

#[derive(Debug, Clone)]
struct SparqlOrderBy {
    expr: FilterExpr,
    desc: bool,
}

#[derive(Debug, Clone)]
enum TermPattern {
    Var(String),
    Term(RdfTerm),
}

#[derive(Debug, Clone)]
enum GraphPattern {
    Triple(TermPattern, TermPattern, TermPattern),
    Graph(TermPattern, Vec<GraphPattern>),
    Optional(Vec<GraphPattern>),
    Filter(FilterExpr),
    Union(Vec<GraphPattern>, Vec<GraphPattern>),
}

#[derive(Debug, Clone)]
enum FilterExpr {
    Var(String),
    Term(RdfTerm),
    Not(Box<FilterExpr>),
    Neg(Box<FilterExpr>),
    Binary {
        left: Box<FilterExpr>,
        op: FilterBinOp,
        right: Box<FilterExpr>,
    },
    Func {
        name: String,
        args: Vec<FilterExpr>,
    },
}

#[derive(Debug, Clone, Copy)]
enum FilterBinOp {
    Or,
    And,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Add,
    Sub,
    Mul,
    Div,
}

// ==================== SPARQL 1.1 Lexer ====================

#[derive(Debug, Clone, PartialEq)]
enum SparqlTok {
    Iri(String),
    Var(String),
    Prefixed(String, String),
    Ident(String),
    Str(String),
    LangTag(String),
    Number(String),
    CaretCaret,
    LBrace,
    RBrace,
    LParen,
    RParen,
    Dot,
    Semi,
    Comma,
    Star,
    Eq,
    NotEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    AndAnd,
    OrOr,
    Bang,
    Plus,
    Minus,
    Slash,
    Eof,
}

fn lex_sparql(src: &str) -> Result<Vec<SparqlTok>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let mut out = Vec::new();

    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        // # line comment
        if c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // IRI <...> vs comparison < / <=
        if c == '<' {
            if chars.get(i + 1) == Some(&'=') {
                out.push(SparqlTok::LtEq);
                i += 2;
                continue;
            }
            if let Some(iri_end) = scan_iri_end(&chars, i) {
                let iri: String = chars[i + 1..iri_end].iter().collect();
                out.push(SparqlTok::Iri(iri));
                i = iri_end + 1;
                continue;
            }
            out.push(SparqlTok::Lt);
            i += 1;
            continue;
        }
        // Variables ?name or $name
        if (c == '?' || c == '$')
            && chars
                .get(i + 1)
                .is_some_and(|ch| ch.is_alphanumeric() || *ch == '_')
        {
            i += 1;
            let mut name = String::new();
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                name.push(chars[i]);
                i += 1;
            }
            out.push(SparqlTok::Var(name));
            continue;
        }
        // String literals "..." or '...'
        if c == '"' || c == '\'' {
            let quote = c;
            let is_triple = chars.get(i + 1) == Some(&quote) && chars.get(i + 2) == Some(&quote);
            i += if is_triple { 3 } else { 1 };
            let mut s = String::new();
            while i < chars.len() {
                if is_triple
                    && chars[i] == quote
                    && chars.get(i + 1) == Some(&quote)
                    && chars.get(i + 2) == Some(&quote)
                {
                    i += 3;
                    break;
                }
                if !is_triple && chars[i] == quote {
                    i += 1;
                    break;
                }
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                    match chars[i] {
                        'n' => s.push('\n'),
                        'r' => s.push('\r'),
                        't' => s.push('\t'),
                        '"' => s.push('"'),
                        '\'' => s.push('\''),
                        '\\' => s.push('\\'),
                        other => s.push(other),
                    }
                    i += 1;
                } else {
                    s.push(chars[i]);
                    i += 1;
                }
            }
            out.push(SparqlTok::Str(s));
            continue;
        }
        // Language tag @en
        if c == '@' && chars.get(i + 1).is_some_and(|ch| ch.is_ascii_alphabetic()) {
            i += 1;
            let mut tag = String::new();
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '-') {
                tag.push(chars[i]);
                i += 1;
            }
            out.push(SparqlTok::LangTag(tag));
            continue;
        }
        // Datatype ^^
        if c == '^' && chars.get(i + 1) == Some(&'^') {
            out.push(SparqlTok::CaretCaret);
            i += 2;
            continue;
        }
        // Number literal
        if c.is_ascii_digit() {
            let mut num = String::new();
            while i < chars.len() && chars[i].is_ascii_digit() {
                num.push(chars[i]);
                i += 1;
            }
            if chars.get(i) == Some(&'.') && chars.get(i + 1).is_some_and(|ch| ch.is_ascii_digit())
            {
                num.push('.');
                i += 1;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    num.push(chars[i]);
                    i += 1;
                }
            }
            out.push(SparqlTok::Number(num));
            continue;
        }
        // Default prefix `:local`
        if c == ':' {
            i += 1;
            let mut local = String::new();
            while i < chars.len() && is_pn_local_char(chars[i]) {
                local.push(chars[i]);
                i += 1;
            }
            out.push(SparqlTok::Prefixed(String::new(), local));
            continue;
        }
        // Identifiers & prefixed names `prefix:local`
        if c.is_alphabetic() || c == '_' {
            let mut id = String::new();
            while i < chars.len()
                && (chars[i].is_alphanumeric() || chars[i] == '_' || chars[i] == '-')
            {
                id.push(chars[i]);
                i += 1;
            }
            if chars.get(i) == Some(&':') {
                i += 1;
                let mut local = String::new();
                while i < chars.len() && is_pn_local_char(chars[i]) {
                    local.push(chars[i]);
                    i += 1;
                }
                out.push(SparqlTok::Prefixed(id, local));
            } else {
                out.push(SparqlTok::Ident(id));
            }
            continue;
        }
        // Multi-char & single-char operators/punctuation
        match (c, chars.get(i + 1)) {
            ('!', Some('=')) => {
                out.push(SparqlTok::NotEq);
                i += 2;
            }
            ('>', Some('=')) => {
                out.push(SparqlTok::GtEq);
                i += 2;
            }
            ('&', Some('&')) => {
                out.push(SparqlTok::AndAnd);
                i += 2;
            }
            ('|', Some('|')) => {
                out.push(SparqlTok::OrOr);
                i += 2;
            }
            ('=', _) => {
                out.push(SparqlTok::Eq);
                i += 1;
            }
            ('>', _) => {
                out.push(SparqlTok::Gt);
                i += 1;
            }
            ('!', _) => {
                out.push(SparqlTok::Bang);
                i += 1;
            }
            ('{', _) => {
                out.push(SparqlTok::LBrace);
                i += 1;
            }
            ('}', _) => {
                out.push(SparqlTok::RBrace);
                i += 1;
            }
            ('(', _) => {
                out.push(SparqlTok::LParen);
                i += 1;
            }
            (')', _) => {
                out.push(SparqlTok::RParen);
                i += 1;
            }
            ('.', _) => {
                out.push(SparqlTok::Dot);
                i += 1;
            }
            (';', _) => {
                out.push(SparqlTok::Semi);
                i += 1;
            }
            (',', _) => {
                out.push(SparqlTok::Comma);
                i += 1;
            }
            ('*', _) => {
                out.push(SparqlTok::Star);
                i += 1;
            }
            ('+', _) => {
                out.push(SparqlTok::Plus);
                i += 1;
            }
            ('-', _) => {
                out.push(SparqlTok::Minus);
                i += 1;
            }
            ('/', _) => {
                out.push(SparqlTok::Slash);
                i += 1;
            }
            _ => return Err(format!("Unexpected character '{c}' in SPARQL query")),
        }
    }
    out.push(SparqlTok::Eof);
    Ok(out)
}

fn scan_iri_end(chars: &[char], start: usize) -> Option<usize> {
    let mut j = start + 1;
    let mut has_iri_marker = false;
    while j < chars.len() {
        let ch = chars[j];
        if ch == '>' {
            return if j > start + 1 && has_iri_marker {
                Some(j)
            } else {
                None
            };
        }
        if ch.is_whitespace() || matches!(ch, '<' | '"' | '{' | '}' | '|' | '^' | '`') {
            return None;
        }
        if matches!(ch, ':' | '/' | '#' | '.') {
            has_iri_marker = true;
        }
        j += 1;
    }
    None
}

fn is_pn_local_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '/')
}

// ==================== SPARQL 1.1 Parser ====================

struct SparqlParser {
    tokens: Vec<SparqlTok>,
    pos: usize,
    prefixes: BTreeMap<String, String>,
}

impl SparqlParser {
    fn new(tokens: Vec<SparqlTok>, prefixes: BTreeMap<String, String>) -> Self {
        Self {
            tokens,
            pos: 0,
            prefixes,
        }
    }

    fn peek(&self) -> &SparqlTok {
        self.tokens.get(self.pos).unwrap_or(&SparqlTok::Eof)
    }

    fn advance(&mut self) -> SparqlTok {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn check_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), SparqlTok::Ident(s) if s.eq_ignore_ascii_case(kw))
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
                "SPARQL syntax error: expected '{kw}', found {:?}",
                self.peek()
            ))
        }
    }

    fn expect_tok(&mut self, expected: &SparqlTok, desc: &str) -> Result<(), String> {
        if self.peek() == expected {
            self.advance();
            Ok(())
        } else {
            Err(format!(
                "SPARQL syntax error: expected {desc}, found {:?}",
                self.peek()
            ))
        }
    }

    fn resolve_prefixed(&self, prefix: &str, local: &str) -> Result<String, String> {
        let base = self
            .prefixes
            .get(prefix)
            .ok_or_else(|| format!("SPARQL error: undeclared PREFIX '{prefix}:'"))?;
        Ok(format!("{base}{local}"))
    }

    fn parse_query(&mut self) -> Result<SparqlStmt, String> {
        // Parse prologue: PREFIX / BASE declarations
        while self.check_kw("PREFIX") || self.check_kw("BASE") {
            if self.match_kw("PREFIX") {
                let prefix = match self.advance() {
                    SparqlTok::Prefixed(p, local) if local.is_empty() => p,
                    other => {
                        return Err(format!("SPARQL PREFIX expects 'name:', found {other:?}"));
                    }
                };
                let iri = match self.advance() {
                    SparqlTok::Iri(i) => i,
                    other => {
                        return Err(format!("SPARQL PREFIX expects <iri>, found {other:?}"));
                    }
                };
                self.prefixes.insert(prefix, iri);
            } else if self.match_kw("BASE") {
                let _ = self.advance();
            }
        }

        if self.check_kw("INSERT") {
            self.parse_insert_or_delete_data(true)
        } else if self.check_kw("DELETE") {
            self.parse_insert_or_delete_data(false)
        } else if self.check_kw("SELECT") {
            Ok(SparqlStmt::Select(self.parse_select()?))
        } else if self.check_kw("CONSTRUCT") {
            Ok(SparqlStmt::Construct(self.parse_construct()?))
        } else {
            Err(format!(
                "Unsupported SPARQL statement starting with {:?}",
                self.peek()
            ))
        }
    }

    fn parse_insert_or_delete_data(&mut self, is_insert: bool) -> Result<SparqlStmt, String> {
        self.advance(); // INSERT or DELETE
        self.expect_kw("DATA")?;
        self.expect_tok(&SparqlTok::LBrace, "'{'")?;

        let mut triples = Vec::new();
        while !matches!(self.peek(), SparqlTok::RBrace | SparqlTok::Eof) {
            if self.match_kw("GRAPH") {
                let graph_iri = self.parse_iri_only()?;
                self.expect_tok(&SparqlTok::LBrace, "'{' after GRAPH")?;
                while !matches!(self.peek(), SparqlTok::RBrace | SparqlTok::Eof) {
                    let batch = self.parse_ground_triples(Some(&graph_iri))?;
                    triples.extend(batch);
                }
                self.expect_tok(&SparqlTok::RBrace, "'}' after GRAPH block")?;
            } else {
                let batch = self.parse_ground_triples(None)?;
                triples.extend(batch);
            }
        }
        self.expect_tok(&SparqlTok::RBrace, "'}'")?;
        if is_insert {
            Ok(SparqlStmt::InsertData(triples))
        } else {
            Ok(SparqlStmt::DeleteData(triples))
        }
    }

    fn parse_iri_only(&mut self) -> Result<String, String> {
        match self.advance() {
            SparqlTok::Iri(s) => Ok(s),
            SparqlTok::Prefixed(p, l) => self.resolve_prefixed(&p, &l),
            other => Err(format!("Expected IRI in SPARQL, found {other:?}")),
        }
    }

    fn parse_ground_triples(&mut self, graph: Option<&str>) -> Result<Vec<RdfTriple>, String> {
        let s = self.parse_ground_term()?;
        let mut triples = Vec::new();
        loop {
            let p = self.parse_ground_predicate()?;
            loop {
                let o = self.parse_ground_term()?;
                triples.push(RdfTriple {
                    subject: s.clone(),
                    predicate: p.clone(),
                    object: o,
                    graph: graph.map(ToOwned::to_owned),
                });
                if matches!(self.peek(), SparqlTok::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            if matches!(self.peek(), SparqlTok::Semi) {
                self.advance();
                if matches!(self.peek(), SparqlTok::Dot | SparqlTok::RBrace) {
                    break;
                }
            } else {
                break;
            }
        }
        if matches!(self.peek(), SparqlTok::Dot) {
            self.advance();
        }
        Ok(triples)
    }

    fn parse_ground_predicate(&mut self) -> Result<RdfTerm, String> {
        if matches!(self.peek(), SparqlTok::Ident(s) if s == "a") {
            self.advance();
            return Ok(RdfTerm::iri(RDF_TYPE));
        }
        self.parse_ground_term()
    }

    fn parse_ground_term(&mut self) -> Result<RdfTerm, String> {
        match self.peek().clone() {
            SparqlTok::Iri(s) => {
                self.advance();
                Ok(RdfTerm::Iri(s))
            }
            SparqlTok::Prefixed(p, l) => {
                self.advance();
                Ok(RdfTerm::Iri(self.resolve_prefixed(&p, &l)?))
            }
            SparqlTok::Str(s) => {
                self.advance();
                let mut lang = None;
                let mut datatype = None;
                if let SparqlTok::LangTag(l) = self.peek().clone() {
                    self.advance();
                    lang = Some(l);
                } else if matches!(self.peek(), SparqlTok::CaretCaret) {
                    self.advance();
                    let dt = self.parse_iri_only()?;
                    // Coerce numeric/boolean XSD typed literals
                    if dt.ends_with("#integer") || dt.ends_with("#int") {
                        if let Ok(i) = s.trim().parse::<i64>() {
                            return Ok(RdfTerm::Int(i));
                        }
                    } else if dt.ends_with("#decimal")
                        || dt.ends_with("#double")
                        || dt.ends_with("#float")
                    {
                        if let Ok(f) = s.trim().parse::<f64>() {
                            return Ok(RdfTerm::Float(f));
                        }
                    } else if dt.ends_with("#boolean") {
                        return Ok(RdfTerm::Bool(s.eq_ignore_ascii_case("true")));
                    }
                    datatype = Some(dt);
                }
                Ok(RdfTerm::Literal {
                    value: s,
                    datatype,
                    lang,
                })
            }
            SparqlTok::Minus => {
                self.advance();
                match self.advance() {
                    SparqlTok::Number(n) => parse_sparql_number(&format!("-{n}")),
                    other => Err(format!("Expected number after '-', found {other:?}")),
                }
            }
            SparqlTok::Number(n) => {
                self.advance();
                parse_sparql_number(&n)
            }
            SparqlTok::Ident(ref s) if s.eq_ignore_ascii_case("true") => {
                self.advance();
                Ok(RdfTerm::Bool(true))
            }
            SparqlTok::Ident(ref s) if s.eq_ignore_ascii_case("false") => {
                self.advance();
                Ok(RdfTerm::Bool(false))
            }
            other => Err(format!("Expected RDF term in SPARQL, found {other:?}")),
        }
    }

    fn parse_select(&mut self) -> Result<SparqlSelect, String> {
        self.expect_kw("SELECT")?;
        let distinct = self.match_kw("DISTINCT") || self.match_kw("REDUCED");

        let mut wildcard = false;
        let mut vars = Vec::new();
        if matches!(self.peek(), SparqlTok::Star) {
            self.advance();
            wildcard = true;
        } else {
            while let SparqlTok::Var(v) = self.peek().clone() {
                self.advance();
                vars.push(v);
            }
            if vars.is_empty() {
                return Err("SPARQL SELECT requires '*' or at least one ?variable".to_owned());
            }
        }

        // Optional FROM / FROM NAMED clauses
        while self.match_kw("FROM") {
            self.match_kw("NAMED");
            let _ = self.parse_iri_only()?;
        }

        self.match_kw("WHERE");
        let where_patterns = self.parse_group_graph_pattern()?;

        // Solution modifiers: ORDER BY, LIMIT, OFFSET
        let mut order_by = Vec::new();
        let mut limit = None;
        let mut offset = None;
        loop {
            if self.match_kw("ORDER") {
                self.expect_kw("BY")?;
                loop {
                    if self.match_kw("DESC") {
                        self.expect_tok(&SparqlTok::LParen, "'(' after DESC")?;
                        let expr = self.parse_filter_expr()?;
                        self.expect_tok(&SparqlTok::RParen, "')' after DESC")?;
                        order_by.push(SparqlOrderBy { expr, desc: true });
                    } else if self.match_kw("ASC") {
                        self.expect_tok(&SparqlTok::LParen, "'(' after ASC")?;
                        let expr = self.parse_filter_expr()?;
                        self.expect_tok(&SparqlTok::RParen, "')' after ASC")?;
                        order_by.push(SparqlOrderBy { expr, desc: false });
                    } else if let SparqlTok::Var(v) = self.peek().clone() {
                        self.advance();
                        order_by.push(SparqlOrderBy {
                            expr: FilterExpr::Var(v),
                            desc: false,
                        });
                    } else {
                        break;
                    }
                }
            } else if self.match_kw("LIMIT") {
                limit = Some(self.parse_usize()?);
            } else if self.match_kw("OFFSET") {
                offset = Some(self.parse_usize()?);
            } else {
                break;
            }
        }

        Ok(SparqlSelect {
            distinct,
            wildcard,
            vars,
            where_patterns,
            order_by,
            limit,
            offset,
        })
    }

    fn parse_construct(&mut self) -> Result<SparqlConstruct, String> {
        self.expect_kw("CONSTRUCT")?;
        self.expect_tok(&SparqlTok::LBrace, "'{' in CONSTRUCT template")?;
        let mut template = Vec::new();
        while !matches!(self.peek(), SparqlTok::RBrace | SparqlTok::Eof) {
            let batch = self.parse_pattern_triples()?;
            template.extend(batch);
        }
        self.expect_tok(&SparqlTok::RBrace, "'}' in CONSTRUCT template")?;
        self.match_kw("WHERE");
        let where_patterns = self.parse_group_graph_pattern()?;
        Ok(SparqlConstruct {
            template,
            where_patterns,
        })
    }

    fn parse_group_graph_pattern(&mut self) -> Result<Vec<GraphPattern>, String> {
        self.expect_tok(&SparqlTok::LBrace, "'{'")?;
        let mut patterns = Vec::new();
        while !matches!(self.peek(), SparqlTok::RBrace | SparqlTok::Eof) {
            if self.match_kw("OPTIONAL") {
                let sub = self.parse_group_graph_pattern()?;
                patterns.push(GraphPattern::Optional(sub));
            } else if self.match_kw("FILTER") {
                let expr = if matches!(self.peek(), SparqlTok::LParen) {
                    self.advance();
                    let e = self.parse_filter_expr()?;
                    self.expect_tok(&SparqlTok::RParen, "')' after FILTER")?;
                    e
                } else {
                    self.parse_filter_expr()?
                };
                patterns.push(GraphPattern::Filter(expr));
            } else if self.match_kw("GRAPH") {
                let g_pat = self.parse_term_pattern()?;
                let sub = self.parse_group_graph_pattern()?;
                patterns.push(GraphPattern::Graph(g_pat, sub));
            } else if matches!(self.peek(), SparqlTok::LBrace) {
                let left = self.parse_group_graph_pattern()?;
                if self.match_kw("UNION") {
                    let right = self.parse_group_graph_pattern()?;
                    patterns.push(GraphPattern::Union(left, right));
                } else {
                    patterns.extend(left);
                }
            } else {
                for (s, p, o) in self.parse_pattern_triples()? {
                    patterns.push(GraphPattern::Triple(s, p, o));
                }
            }
            if matches!(self.peek(), SparqlTok::Dot) {
                self.advance();
            }
        }
        self.expect_tok(&SparqlTok::RBrace, "'}'")?;
        Ok(patterns)
    }

    fn parse_pattern_triples(
        &mut self,
    ) -> Result<Vec<(TermPattern, TermPattern, TermPattern)>, String> {
        let s = self.parse_term_pattern()?;
        let mut out = Vec::new();
        loop {
            let p = if matches!(self.peek(), SparqlTok::Ident(id) if id == "a") {
                self.advance();
                TermPattern::Term(RdfTerm::iri(RDF_TYPE))
            } else {
                self.parse_term_pattern()?
            };
            loop {
                let o = self.parse_term_pattern()?;
                out.push((s.clone(), p.clone(), o));
                if matches!(self.peek(), SparqlTok::Comma) {
                    self.advance();
                } else {
                    break;
                }
            }
            if matches!(self.peek(), SparqlTok::Semi) {
                self.advance();
                if matches!(self.peek(), SparqlTok::Dot | SparqlTok::RBrace) {
                    break;
                }
            } else {
                break;
            }
        }
        if matches!(self.peek(), SparqlTok::Dot) {
            self.advance();
        }
        Ok(out)
    }

    fn parse_term_pattern(&mut self) -> Result<TermPattern, String> {
        if let SparqlTok::Var(name) = self.peek().clone() {
            self.advance();
            return Ok(TermPattern::Var(name));
        }
        Ok(TermPattern::Term(self.parse_ground_term()?))
    }

    fn parse_usize(&mut self) -> Result<usize, String> {
        match self.advance() {
            SparqlTok::Number(n) => n
                .parse::<usize>()
                .map_err(|_| format!("Expected integer in SPARQL, found '{n}'")),
            other => Err(format!("Expected integer in SPARQL, found {other:?}")),
        }
    }

    // ---- FILTER expression parser ----

    fn parse_filter_expr(&mut self) -> Result<FilterExpr, String> {
        self.parse_filter_or()
    }

    fn parse_filter_or(&mut self) -> Result<FilterExpr, String> {
        let mut left = self.parse_filter_and()?;
        while matches!(self.peek(), SparqlTok::OrOr) {
            self.advance();
            let right = self.parse_filter_and()?;
            left = FilterExpr::Binary {
                left: Box::new(left),
                op: FilterBinOp::Or,
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_filter_and(&mut self) -> Result<FilterExpr, String> {
        let mut left = self.parse_filter_cmp()?;
        while matches!(self.peek(), SparqlTok::AndAnd) {
            self.advance();
            let right = self.parse_filter_cmp()?;
            left = FilterExpr::Binary {
                left: Box::new(left),
                op: FilterBinOp::And,
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_filter_cmp(&mut self) -> Result<FilterExpr, String> {
        let left = self.parse_filter_add()?;
        let op = match self.peek() {
            SparqlTok::Eq => Some(FilterBinOp::Eq),
            SparqlTok::NotEq => Some(FilterBinOp::NotEq),
            SparqlTok::Lt => Some(FilterBinOp::Lt),
            SparqlTok::LtEq => Some(FilterBinOp::LtEq),
            SparqlTok::Gt => Some(FilterBinOp::Gt),
            SparqlTok::GtEq => Some(FilterBinOp::GtEq),
            _ => None,
        };
        if let Some(op) = op {
            self.advance();
            let right = self.parse_filter_add()?;
            return Ok(FilterExpr::Binary {
                left: Box::new(left),
                op,
                right: Box::new(right),
            });
        }
        Ok(left)
    }

    fn parse_filter_add(&mut self) -> Result<FilterExpr, String> {
        let mut left = self.parse_filter_mul()?;
        loop {
            let op = match self.peek() {
                SparqlTok::Plus => FilterBinOp::Add,
                SparqlTok::Minus => FilterBinOp::Sub,
                _ => break,
            };
            self.advance();
            let right = self.parse_filter_mul()?;
            left = FilterExpr::Binary {
                left: Box::new(left),
                op,
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_filter_mul(&mut self) -> Result<FilterExpr, String> {
        let mut left = self.parse_filter_unary()?;
        loop {
            let op = match self.peek() {
                SparqlTok::Star => FilterBinOp::Mul,
                SparqlTok::Slash => FilterBinOp::Div,
                _ => break,
            };
            self.advance();
            let right = self.parse_filter_unary()?;
            left = FilterExpr::Binary {
                left: Box::new(left),
                op,
                right: Box::new(right),
            };
        }
        Ok(left)
    }

    fn parse_filter_unary(&mut self) -> Result<FilterExpr, String> {
        if matches!(self.peek(), SparqlTok::Bang) {
            self.advance();
            return Ok(FilterExpr::Not(Box::new(self.parse_filter_unary()?)));
        }
        if matches!(self.peek(), SparqlTok::Minus) {
            self.advance();
            return Ok(FilterExpr::Neg(Box::new(self.parse_filter_unary()?)));
        }
        self.parse_filter_atom()
    }

    fn parse_filter_atom(&mut self) -> Result<FilterExpr, String> {
        match self.peek().clone() {
            SparqlTok::LParen => {
                self.advance();
                let e = self.parse_filter_expr()?;
                self.expect_tok(&SparqlTok::RParen, "')' in FILTER expression")?;
                Ok(e)
            }
            SparqlTok::Var(v) => {
                self.advance();
                Ok(FilterExpr::Var(v))
            }
            SparqlTok::Ident(name)
                if !name.eq_ignore_ascii_case("true") && !name.eq_ignore_ascii_case("false") =>
            {
                self.advance();
                self.expect_tok(&SparqlTok::LParen, "'(' after SPARQL function")?;
                let mut args = Vec::new();
                while !matches!(self.peek(), SparqlTok::RParen | SparqlTok::Eof) {
                    args.push(self.parse_filter_expr()?);
                    if matches!(self.peek(), SparqlTok::Comma) {
                        self.advance();
                    } else {
                        break;
                    }
                }
                self.expect_tok(&SparqlTok::RParen, "')' after SPARQL function arguments")?;
                Ok(FilterExpr::Func { name, args })
            }
            _ => Ok(FilterExpr::Term(self.parse_ground_term()?)),
        }
    }
}

fn parse_sparql_number(n: &str) -> Result<RdfTerm, String> {
    if n.contains('.') {
        let f = n
            .parse::<f64>()
            .map_err(|_| format!("Invalid SPARQL float '{n}'"))?;
        Ok(RdfTerm::Float(f))
    } else {
        let i = n
            .parse::<i64>()
            .map_err(|_| format!("Invalid SPARQL integer '{n}'"))?;
        Ok(RdfTerm::Int(i))
    }
}
