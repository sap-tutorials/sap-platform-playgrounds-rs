//! Pre-seeded educational SAP datasets shared across CAP, Python (`hdbcli`/`hana_ml`),
//! and the Virtual SAP Business AI Platform Mesh:
//! - Bookshop (`Books`, `Authors`, `Orders`)
//! - Public `/DMO/*` Flight Reference (`CARRIER`, `FLIGHT`, `TRAVEL`)
//! - Sample SAP HANA Cloud Vector Engine corpus (`SAP_DOCS_VECTORS`) + deterministic
//!   semantic embedding & similarity helpers.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedTable {
    pub name: String,
    pub columns: Vec<String>,
    pub rows: Vec<BTreeMap<String, Value>>,
}

fn row(pairs: &[(&str, Value)]) -> BTreeMap<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

pub fn bookshop_seed_tables() -> Vec<SeedTable> {
    vec![
        SeedTable {
            name: "Authors".to_owned(),
            columns: vec!["ID".into(), "name".into(), "country".into()],
            rows: vec![
                row(&[
                    ("ID", json!(101)),
                    ("name", json!("Emily Bronte")),
                    ("country", json!("GB")),
                ]),
                row(&[
                    ("ID", json!(107)),
                    ("name", json!("Charlotte Bronte")),
                    ("country", json!("GB")),
                ]),
                row(&[
                    ("ID", json!(150)),
                    ("name", json!("Edgar Allan Poe")),
                    ("country", json!("US")),
                ]),
                row(&[
                    ("ID", json!(170)),
                    ("name", json!("Richard Carpenter")),
                    ("country", json!("US")),
                ]),
            ],
        },
        SeedTable {
            name: "Books".to_owned(),
            columns: vec![
                "ID".into(),
                "title".into(),
                "descr".into(),
                "author_ID".into(),
                "stock".into(),
                "price".into(),
                "currency_code".into(),
            ],
            rows: vec![
                row(&[
                    ("ID", json!(201)),
                    ("title", json!("Wuthering Heights")),
                    ("descr", json!("Classic Yorkshire moors novel")),
                    ("author_ID", json!(101)),
                    ("stock", json!(12)),
                    ("price", json!(11.11)),
                    ("currency_code", json!("GBP")),
                ]),
                row(&[
                    ("ID", json!(207)),
                    ("title", json!("Jane Eyre")),
                    ("descr", json!("Coming-of-age classic")),
                    ("author_ID", json!(107)),
                    ("stock", json!(11)),
                    ("price", json!(12.34)),
                    ("currency_code", json!("GBP")),
                ]),
                row(&[
                    ("ID", json!(251)),
                    ("title", json!("The Raven")),
                    ("descr", json!("Narrative poem")),
                    ("author_ID", json!(150)),
                    ("stock", json!(333)),
                    ("price", json!(13.13)),
                    ("currency_code", json!("USD")),
                ]),
                row(&[
                    ("ID", json!(252)),
                    ("title", json!("Eleonora")),
                    ("descr", json!("Short story")),
                    ("author_ID", json!(150)),
                    ("stock", json!(555)),
                    ("price", json!(14.0)),
                    ("currency_code", json!("USD")),
                ]),
                row(&[
                    ("ID", json!(271)),
                    ("title", json!("Catweazle")),
                    ("descr", json!("Time-travel fantasy")),
                    ("author_ID", json!(170)),
                    ("stock", json!(22)),
                    ("price", json!(15.5)),
                    ("currency_code", json!("EUR")),
                ]),
            ],
        },
        SeedTable {
            name: "Orders".to_owned(),
            columns: vec![
                "ID".into(),
                "book_ID".into(),
                "quantity".into(),
                "buyer".into(),
                "total".into(),
            ],
            rows: vec![row(&[
                ("ID", json!("ord-1001")),
                ("book_ID", json!(201)),
                ("quantity", json!(2)),
                ("buyer", json!("alice@sap.example")),
                ("total", json!(22.22)),
            ])],
        },
    ]
}

pub fn dmo_seed_tables() -> Vec<SeedTable> {
    vec![
        SeedTable {
            name: "/DMO/CARRIER".to_owned(),
            columns: vec!["CARRIER_ID".into(), "NAME".into(), "CURRENCY_CODE".into()],
            rows: vec![
                row(&[
                    ("CARRIER_ID", json!("LH")),
                    ("NAME", json!("Lufthansa")),
                    ("CURRENCY_CODE", json!("EUR")),
                ]),
                row(&[
                    ("CARRIER_ID", json!("SQ")),
                    ("NAME", json!("Singapore Airlines")),
                    ("CURRENCY_CODE", json!("SGD")),
                ]),
                row(&[
                    ("CARRIER_ID", json!("UA")),
                    ("NAME", json!("United Airlines")),
                    ("CURRENCY_CODE", json!("USD")),
                ]),
                row(&[
                    ("CARRIER_ID", json!("AA")),
                    ("NAME", json!("American Airlines")),
                    ("CURRENCY_CODE", json!("USD")),
                ]),
            ],
        },
        SeedTable {
            name: "/DMO/FLIGHT".to_owned(),
            columns: vec![
                "CARRIER_ID".into(),
                "CONNECTION_ID".into(),
                "FLIGHT_DATE".into(),
                "PRICE".into(),
                "CURRENCY_CODE".into(),
                "SEATS_MAX".into(),
                "SEATS_OCCUPIED".into(),
            ],
            rows: vec![
                row(&[
                    ("CARRIER_ID", json!("LH")),
                    ("CONNECTION_ID", json!("0400")),
                    ("FLIGHT_DATE", json!("2027-02-14")),
                    ("PRICE", json!(680.0)),
                    ("CURRENCY_CODE", json!("EUR")),
                    ("SEATS_MAX", json!(330)),
                    ("SEATS_OCCUPIED", json!(295)),
                ]),
                row(&[
                    ("CARRIER_ID", json!("LH")),
                    ("CONNECTION_ID", json!("0402")),
                    ("FLIGHT_DATE", json!("2027-03-01")),
                    ("PRICE", json!(745.0)),
                    ("CURRENCY_CODE", json!("EUR")),
                    ("SEATS_MAX", json!(330)),
                    ("SEATS_OCCUPIED", json!(310)),
                ]),
                row(&[
                    ("CARRIER_ID", json!("SQ")),
                    ("CONNECTION_ID", json!("0012")),
                    ("FLIGHT_DATE", json!("2027-02-20")),
                    ("PRICE", json!(1240.0)),
                    ("CURRENCY_CODE", json!("SGD")),
                    ("SEATS_MAX", json!(380)),
                    ("SEATS_OCCUPIED", json!(342)),
                ]),
                row(&[
                    ("CARRIER_ID", json!("UA")),
                    ("CONNECTION_ID", json!("0059")),
                    ("FLIGHT_DATE", json!("2027-02-25")),
                    ("PRICE", json!(890.0)),
                    ("CURRENCY_CODE", json!("USD")),
                    ("SEATS_MAX", json!(290)),
                    ("SEATS_OCCUPIED", json!(215)),
                ]),
            ],
        },
        SeedTable {
            name: "/DMO/TRAVEL".to_owned(),
            columns: vec![
                "TRAVEL_ID".into(),
                "AGENCY_ID".into(),
                "CUSTOMER_ID".into(),
                "TOTAL_PRICE".into(),
                "CURRENCY_CODE".into(),
                "STATUS".into(),
                "DESCRIPTION".into(),
            ],
            rows: vec![
                row(&[
                    ("TRAVEL_ID", json!("00000001")),
                    ("AGENCY_ID", json!("070001")),
                    ("CUSTOMER_ID", json!("000001")),
                    ("TOTAL_PRICE", json!(1420.0)),
                    ("CURRENCY_CODE", json!("EUR")),
                    ("STATUS", json!("A")),
                    ("DESCRIPTION", json!("SAP TechEd Europe")),
                ]),
                row(&[
                    ("TRAVEL_ID", json!("00000002")),
                    ("AGENCY_ID", json!("070002")),
                    ("CUSTOMER_ID", json!("000002")),
                    ("TOTAL_PRICE", json!(2150.0)),
                    ("CURRENCY_CODE", json!("USD")),
                    ("STATUS", json!("O")),
                    ("DESCRIPTION", json!("Customer AI Workshop")),
                ]),
            ],
        },
    ]
}

/// Deterministic 8-dimensional semantic embedding for educational SAP HANA Cloud Vector Engine
/// and SAP Generative AI Hub tutorials. Topics cluster naturally so `COSINE_SIMILARITY` returns
/// realistic top-k matches offline.
pub fn deterministic_embedding(text: &str) -> Vec<f64> {
    let lower = text.to_ascii_lowercase();
    let topic_keywords: [&[&str]; 8] = [
        &[
            "cap", "cds", "odata", "service", "bookshop", "node", "cql", "entity",
        ],
        &[
            "hana",
            "vector",
            "sql",
            "cosine",
            "embedding",
            "database",
            "hdbcli",
            "ml",
        ],
        &[
            "ai",
            "llm",
            "genai",
            "prompt",
            "hub",
            "rag",
            "gpt",
            "openai",
            "langchain",
            "core",
        ],
        &[
            "abap", "rap", "flight", "dmo", "clean", "adt", "bdef", "ddls",
        ],
        &[
            "platform",
            "cloudfoundry",
            "cf",
            "kyma",
            "mta",
            "subaccount",
            "entitlement",
            "btp",
        ],
        &[
            "security",
            "xsuaa",
            "oauth",
            "jwt",
            "scope",
            "approuter",
            "role",
            "xs-app",
            "xs-security",
        ],
        &[
            "destination",
            "connector",
            "onpremise",
            "mesh",
            "event",
            "integration",
            "api",
        ],
        &[
            "fiori",
            "ui5",
            "ux",
            "horizon",
            "annotation",
            "table",
            "frontend",
        ],
    ];

    let mut vec = vec![0.05_f64; 8];
    for (i, keywords) in topic_keywords.iter().enumerate() {
        for kw in *keywords {
            if lower.contains(kw) {
                vec[i] += 1.0;
            }
        }
    }
    // Small deterministic hash perturbation so distinct texts have distinct non-zero vectors
    let mut hash: u64 = 14695981039346656037;
    for b in lower.bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(1099511628211);
    }
    for (i, v) in vec.iter_mut().enumerate() {
        let nibble = ((hash >> (i * 8)) & 0xff) as f64 / 255.0;
        *v += nibble * 0.12;
    }
    let norm = vec.iter().map(|x| x * x).sum::<f64>().sqrt().max(1e-9);
    for v in &mut vec {
        *v = (*v / norm * 10_000.0).round() / 10_000.0;
    }
    vec
}

pub fn cosine_similarity(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().min(b.len());
    if n == 0 {
        return 0.0;
    }
    let mut dot = 0.0;
    let mut na = 0.0;
    let mut nb = 0.0;
    for i in 0..n {
        dot += a[i] * b[i];
        na += a[i] * a[i];
        nb += b[i] * b[i];
    }
    let denom = na.sqrt() * nb.sqrt();
    if denom <= 1e-12 { 0.0 } else { dot / denom }
}

pub fn l2_distance(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().min(b.len());
    let mut sum = 0.0;
    for i in 0..n {
        let d = a[i] - b[i];
        sum += d * d;
    }
    sum.sqrt()
}

pub fn hana_vector_seed_table() -> SeedTable {
    let docs = [
        (
            1,
            "SAP HANA Cloud Vector Engine",
            "Store embeddings with REAL_VECTOR and rank semantic similarity using COSINE_SIMILARITY in SQL.",
        ),
        (
            2,
            "SAP CAP OData V4 Services",
            "Define CDS entities, associations, and Node.js service handlers with CQL SELECT and @requires RBAC.",
        ),
        (
            3,
            "Generative AI Hub on SAP AI Core",
            "Build RAG pipelines with OpenAI and LangChain proxies via gen_ai_hub and SAP HANA Cloud embeddings.",
        ),
        (
            4,
            "AppRouter and OAuth 2.0 Security",
            "Configure xs-app.json routes, xs-security.json scopes, and JWT validation on SAP Business AI Platform.",
        ),
        (
            5,
            "Clean Core ABAP Cloud and RAP",
            "Use Language Version 5 ABAP Cloud, CDS View Entities, and Managed RAP with /DMO/ Flight models.",
        ),
        (
            6,
            "Multi-Target Applications on Cloud Foundry",
            "Package CAP services and AppRouter with mta.yaml requires and provides bindings for Cloud Foundry runtime on SAP platform.",
        ),
    ];

    let rows = docs
        .into_iter()
        .map(|(id, title, content)| {
            let emb = deterministic_embedding(&format!("{title} {content}"));
            let emb_str = format!(
                "[{}]",
                emb.iter()
                    .map(|v| format!("{v:.4}"))
                    .collect::<Vec<_>>()
                    .join(",")
            );
            row(&[
                ("ID", json!(id)),
                ("TITLE", json!(title)),
                ("CONTENT", json!(content)),
                ("EMBEDDING", json!(emb_str)),
            ])
        })
        .collect();

    SeedTable {
        name: "SAP_DOCS_VECTORS".to_owned(),
        columns: vec![
            "ID".into(),
            "TITLE".into(),
            "CONTENT".into(),
            "EMBEDDING".into(),
        ],
        rows,
    }
}
