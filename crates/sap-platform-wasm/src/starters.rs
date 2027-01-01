//! Curated educational starter templates for all 4 runtimes (`cap`, `python`, `platform`, `mesh`)
//! using approved **SAP Business AI Platform** naming.

use sap_playground_core::{RuntimeKind, WorkspaceFile, deterministic_embedding};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StarterRequest {
    pub method: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickEndpoint {
    pub label: String,
    pub method: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StarterTemplate {
    pub id: String,
    pub runtime: RuntimeKind,
    pub title: String,
    pub subtitle: String,
    pub description: String,
    pub default_file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_request: Option<StarterRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quick_endpoints: Vec<QuickEndpoint>,
    pub files: Vec<WorkspaceFile>,
}

fn wf(name: &str, lang: &str, content: &str) -> WorkspaceFile {
    WorkspaceFile {
        name: name.to_owned(),
        lang: Some(lang.to_owned()),
        content: content.trim_start_matches('\n').to_owned(),
    }
}

/// Returns curated starter templates across CAP, Python, SAP Business AI Platform Simulator, and Mesh.
pub fn get_starter_templates() -> Vec<StarterTemplate> {
    vec![
        cap_bookshop_starter(),
        cap_rbac_starter(),
        cap_ai_orchestration_starter(),
        cap_fiori_elements_starter(),
        python_hana_rag_starter(),
        python_hana_ml_starter(),
        python_hana_knowledge_graph_starter(),
        python_code_based_agents_starter(),
        python_hana_ml_eda_starter(),
        platform_mta_security_starter(),
        platform_onprem_connector_starter(),
        platform_cli_cis_kyma_starter(),
        mesh_approuter_cap_abap_starter(),
        mesh_python_ai_cap_starter(),
    ]
}

fn cap_bookshop_starter() -> StarterTemplate {
    StarterTemplate {
        id: "cap-bookshop".to_owned(),
        runtime: RuntimeKind::Cap,
        title: "CAP Bookshop OData V4 Service".to_owned(),
        subtitle: "CDS domain model, Node.js handlers & CQL".to_owned(),
        description: "Define CDS entities with managed aspects, serve an OData V4 CatalogService, and run Node.js handlers with CQL SELECT/UPDATE/INSERT on SAP Business AI Platform.".to_owned(),
        default_file: "srv/cat-service.js".to_owned(),
        default_request: Some(StarterRequest {
            method: "GET".to_owned(),
            path: "/odata/v4/catalog/Books?$orderby=price desc&$expand=author".to_owned(),
            body: None,
        }),
        default_command: None,
        quick_endpoints: vec![
            QuickEndpoint {
                label: "List Books + Author".to_owned(),
                method: "GET".to_owned(),
                path: "/odata/v4/catalog/Books?$orderby=price desc&$expand=author".to_owned(),
                body: None,
            },
            QuickEndpoint {
                label: "Submit Order (POST)".to_owned(),
                method: "POST".to_owned(),
                path: "/odata/v4/catalog/submitOrder".to_owned(),
                body: Some(r#"{"book": 201, "quantity": 2}"#.to_owned()),
            },
            QuickEndpoint {
                label: "OData $metadata".to_owned(),
                method: "GET".to_owned(),
                path: "/odata/v4/catalog/$metadata".to_owned(),
                body: None,
            },
        ],
        files: vec![
            wf(
                "db/schema.cds",
                "cds",
                r#"
namespace my.bookshop;
using { cuid, managed, Currency } from '@sap/cds/common';

entity Authors : managed {
  key ID  : Integer;
  name    : String(111) @assert.notNull;
  country : String(3);
  books   : Association to many Books on books.author = $self;
}

entity Books : managed {
  key ID   : Integer;
  title    : String(111) @assert.notNull;
  descr    : String(500);
  author   : Association to Authors;
  stock    : Integer default 0 @assert.range: [0, 10000];
  price    : Decimal(9,2);
  currency : Currency;
}

entity Orders : cuid, managed {
  book     : Association to Books;
  quantity : Integer @assert.notNull @assert.range: [1, 100];
  buyer    : String(111);
  total    : Decimal(9,2);
}
"#,
            ),
            wf(
                "srv/cat-service.cds",
                "cds",
                r#"
using { my.bookshop as my } from '../db/schema';

service CatalogService @(path: '/odata/v4/catalog') {
  entity Books as projection on my.Books;
  @readonly entity Authors as projection on my.Authors;
  entity Orders as projection on my.Orders;

  action submitOrder(book: Integer, quantity: Integer) returns { stock: Integer };
  function getTopBooks(limit: Integer) returns array of Books;
}
"#,
            ),
            wf(
                "srv/cat-service.js",
                "js",
                r#"
const cds = require('@sap/cds');

module.exports = cds.service.impl(async function() {
  const { Books, Orders } = this.entities;

  this.after('READ', 'Books', (each) => {
    if (each.stock > 111) {
      each.title += ' -- 11% discount!';
    }
  });

  this.on('submitOrder', async (req) => {
    const { book, quantity } = req.data;
    if (!quantity || quantity < 1) {
      return req.reject(400, 'Order quantity must be at least 1');
    }
    const found = await SELECT.one.from(Books).where({ ID: book });
    if (!found) {
      return req.reject(404, `Book ${book} not found`);
    }
    if (quantity > found.stock) {
      return req.reject(400, `Insufficient stock: requested ${quantity}, available ${found.stock}`);
    }
    await UPDATE(Books).set({ stock: { '-=': quantity } }).where({ ID: book });
    const total = Math.round(found.price * quantity * 100) / 100;
    await INSERT.into(Orders).entries({
      book_ID: book,
      quantity,
      buyer: req.user.id,
      total
    });
    const updated = await SELECT.one.from(Books).where({ ID: book });
    console.log(`Ordered ${quantity}x ${found.title}; remaining stock=${updated.stock}`);
    return { stock: updated.stock };
  });

  this.on('getTopBooks', async (req) => {
    const limit = req.data.limit || 2;
    return await SELECT.from(Books).orderBy('stock desc').limit(limit);
  });
});
"#,
            ),
        ],
    }
}

fn cap_rbac_starter() -> StarterTemplate {
    StarterTemplate {
        id: "cap-rbac-admin".to_owned(),
        runtime: RuntimeKind::Cap,
        title: "CAP 10 RBAC & Validation Guardrails".to_owned(),
        subtitle: "@requires, @restrict & @assert.notNull".to_owned(),
        description: "Test role-based access control across Admin, Viewer, and Anonymous personas with CAP 10 @requires, @restrict, and ASSERT_NOT_NULL input validation.".to_owned(),
        default_file: "srv/admin-service.cds".to_owned(),
        default_request: Some(StarterRequest {
            method: "GET".to_owned(),
            path: "/odata/v4/admin/Books".to_owned(),
            body: None,
        }),
        default_command: None,
        quick_endpoints: vec![
            QuickEndpoint {
                label: "Read Books (Viewer/Admin)".to_owned(),
                method: "GET".to_owned(),
                path: "/odata/v4/admin/Books".to_owned(),
                body: None,
            },
            QuickEndpoint {
                label: "Create Book (Admin only)".to_owned(),
                method: "POST".to_owned(),
                path: "/odata/v4/admin/Books".to_owned(),
                body: Some(r#"{"ID": 901, "title": "Clean Core Guide", "stock": 25, "price": 29.99}"#.to_owned()),
            },
        ],
        files: vec![
            wf(
                "db/schema.cds",
                "cds",
                r#"
namespace my.bookshop;

entity Books {
  key ID : Integer;
  title  : String(111) @assert.notNull;
  stock  : Integer default 0 @assert.range: [0, 1000];
  price  : Decimal(9,2);
}
"#,
            ),
            wf(
                "srv/admin-service.cds",
                "cds",
                r#"
using { my.bookshop as my } from '../db/schema';

service AdminService @(path: '/odata/v4/admin', requires: 'authenticated-user') {
  @restrict: [
    { grant: ['READ'], to: 'viewer' },
    { grant: '*', to: 'admin' }
  ]
  entity Books as projection on my.Books;
}
"#,
            ),
        ],
    }
}

fn python_hana_rag_starter() -> StarterTemplate {
    StarterTemplate {
        id: "python-hana-rag".to_owned(),
        runtime: RuntimeKind::Python,
        title: "SAP HANA Cloud Vector Engine + GenAI Hub RAG".to_owned(),
        subtitle: "REAL_VECTOR, COSINE_SIMILARITY & gen_ai_hub".to_owned(),
        description: "Generate embeddings with SAP Generative AI Hub, query top-k similar documents in SAP HANA Cloud Vector Engine via hdbcli, and synthesize a grounded answer.".to_owned(),
        default_file: "main.py".to_owned(),
        default_request: None,
        default_command: None,
        quick_endpoints: Vec::new(),
        files: vec![wf(
            "main.py",
            "python",
            r#"
import json
from hdbcli import dbapi
from gen_ai_hub.proxy.native.openai import embeddings, chat

query = "How does SAP HANA Cloud Vector Engine rank embeddings with COSINE_SIMILARITY?"

# 1. Create deterministic embedding via SAP Generative AI Hub proxy
emb_resp = embeddings.create(model_name="text-embedding-3-small", input=query)
query_vec = emb_resp.data[0].embedding

# 2. Retrieve top-2 semantically similar SAP documentation rows from SAP HANA Cloud
with dbapi.connect(address="sandbox.hana.cloud.sap.internal", port=443, user="DBADMIN", password="pw") as conn:
    cur = conn.cursor()
    cur.execute(
        "SELECT TITLE, CONTENT, COSINE_SIMILARITY(EMBEDDING, TO_REAL_VECTOR(?)) AS SCORE "
        "FROM SAP_DOCS_VECTORS ORDER BY SCORE DESC LIMIT 2",
        (json.dumps(query_vec),),
    )
    hits = cur.fetchall()

context = "\n".join([f"- {title} (score={score:.3f}): {content}" for title, content, score in hits])
print("Retrieved SAP HANA Cloud context:\n" + context)

# 3. Synthesize grounded response with SAP Generative AI Hub
completion = chat.completions.create(
    model_name="gpt-4o",
    messages=[
        {"role": "system", "content": "Answer concisely using the SAP HANA Cloud context."},
        {"role": "user", "content": f"Context:\n{context}\n\nQuestion: {query}"},
    ],
    temperature=0.0,
)
print("\nAnswer:", completion.choices[0].message.content)
"#,
        )],
    }
}

fn python_hana_ml_starter() -> StarterTemplate {
    StarterTemplate {
        id: "python-hana-ml".to_owned(),
        runtime: RuntimeKind::Python,
        title: "SAP HANA ML DataFrame & AI Core SDK".to_owned(),
        subtitle: "hana_ml, cfenv & ai_core_sdk on Cloud Foundry".to_owned(),
        description: "Inspect Cloud Foundry runtime on SAP platform service bindings with cfenv, query /DMO/FLIGHT with hana_ml DataFrames, and list active SAP AI Core deployments.".to_owned(),
        default_file: "main.py".to_owned(),
        default_request: None,
        default_command: None,
        quick_endpoints: Vec::new(),
        files: vec![wf(
            "main.py",
            "python",
            r#"
import cfenv
from hana_ml import dataframe
from ai_core_sdk.ai_core_v2_client import AICoreV2Client
from sap.cf_logging import cf_logging

cf_logging.init()
logger = cf_logging.get_logger("flight-analytics")
logger.info("Starting analytics worker on SAP Business AI Platform")

env = cfenv.AppEnv()
hana_svc = env.get_service(label="hana")
print("Bound SAP HANA Cloud host:", hana_svc.credentials["host"])

cc = dataframe.ConnectionContext(address=hana_svc.credentials["host"], port=443)
df = (
    cc.table("/DMO/FLIGHT")
    .filter("CARRIER_ID = 'LH'")
    .select("CARRIER_ID", "CONNECTION_ID", "FLIGHT_DATE", "PRICE", "CURRENCY_CODE")
    .sort("PRICE", desc=True)
)
print("\nLufthansa flights from /DMO/FLIGHT:")
print(df.collect())

ai_client = AICoreV2Client(base_url="https://api.ai.sandbox.sap.internal/v2")
deployments = ai_client.deployment.query()
print(f"\nActive SAP AI Core deployments ({deployments.count}):")
for dep in deployments.resources:
    print(f"  - {dep.id}: {dep.model_name} [{dep.status}]")
"#,
        )],
    }
}

fn platform_mta_security_starter() -> StarterTemplate {
    StarterTemplate {
        id: "platform-mta-security".to_owned(),
        runtime: RuntimeKind::Platform,
        title: "MTA Build, Deploy & XSUAA Route Debugger".to_owned(),
        subtitle: "mta.yaml, xs-security.json, xs-app.json & cf/btp CLI".to_owned(),
        description: "Build and deploy a Multi-Target Application to Cloud Foundry runtime on SAP platform, inspect VCAP_SERVICES bindings, and trace OAuth 2.0 service on SAP platform scopes through AppRouter.".to_owned(),
        default_file: "mta.yaml".to_owned(),
        default_request: Some(StarterRequest {
            method: "GET".to_owned(),
            path: "/api/catalog/Books".to_owned(),
            body: None,
        }),
        default_command: Some("mbt build && cf deploy mta_archives/bookshop-mta_1.0.0.mtar && cf apps && cf services".to_owned()),
        quick_endpoints: Vec::new(),
        files: vec![
            wf(
                "mta.yaml",
                "yaml",
                r#"
_schema-version: "3.3.0"
ID: bookshop-mta
version: 1.0.0
description: CAP Bookshop on Cloud Foundry runtime on SAP platform
modules:
  - name: bookshop-approuter
    type: approuter.nodejs
    path: router
    build-parameters:
      builder: npm
    requires:
      - name: bookshop-xsuaa
      - name: bookshop-destination
      - name: bookshop-srv-api
        group: destinations
        properties:
          name: cap-bookshop
          forwardAuthToken: true
  - name: bookshop-srv
    type: nodejs
    path: srv
    build-parameters:
      builder: npm-ci
    parameters:
      memory: 512M
    provides:
      - name: bookshop-srv-api
    requires:
      - name: bookshop-hana
      - name: bookshop-xsuaa
resources:
  - name: bookshop-hana
    type: com.sap.xs.hdi-container
    parameters:
      service: hana
      service-plan: hdi-shared
  - name: bookshop-xsuaa
    type: org.cloudfoundry.managed-service
    parameters:
      service: xsuaa
      service-plan: application
      path: ./xs-security.json
  - name: bookshop-destination
    type: org.cloudfoundry.managed-service
    parameters:
      service: destination
      service-plan: lite
"#,
            ),
            wf(
                "xs-security.json",
                "json",
                r#"
{
  "xsappname": "bookshop-mta",
  "tenant-mode": "dedicated",
  "scopes": [
    { "name": "$XSAPPNAME.Viewer", "description": "Read Bookshop catalog" },
    { "name": "$XSAPPNAME.Admin", "description": "Manage Bookshop catalog" }
  ],
  "role-templates": [
    { "name": "Viewer", "scope-references": ["$XSAPPNAME.Viewer"] },
    { "name": "Admin", "scope-references": ["$XSAPPNAME.Viewer", "$XSAPPNAME.Admin"] }
  ],
  "oauth2-configuration": {
    "redirect-uris": ["https://*.cfapps.eu10.hana.ondemand.com/**"]
  }
}
"#,
            ),
            wf(
                "xs-app.json",
                "json",
                r#"
{
  "welcomeFile": "/index.html",
  "authenticationMethod": "route",
  "routes": [
    {
      "source": "^/api/catalog/(.*)$",
      "target": "/odata/v4/catalog/$1",
      "destination": "cap-bookshop",
      "authenticationType": "xsuaa",
      "scope": {
        "GET": ["$XSAPPNAME.Viewer", "$XSAPPNAME.Admin"],
        "POST": "$XSAPPNAME.Admin"
      }
    }
  ]
}
"#,
            ),
        ],
    }
}

fn platform_onprem_connector_starter() -> StarterTemplate {
    StarterTemplate {
        id: "platform-onprem-cc".to_owned(),
        runtime: RuntimeKind::Platform,
        title: "On-Premise SAP S/4HANA & Cloud Connector".to_owned(),
        subtitle: "Destination service on SAP platform & PrincipalPropagation".to_owned(),
        description: "Configure an OnPremise destination with PrincipalPropagation and trace virtual-to-internal Cloud Connector tunnel resolution for SAP S/4HANA OData V4 APIs.".to_owned(),
        default_file: "destinations.json".to_owned(),
        default_request: Some(StarterRequest {
            method: "GET".to_owned(),
            path: "/erp/Flights".to_owned(),
            body: None,
        }),
        default_command: Some("btp target && cf services".to_owned()),
        quick_endpoints: Vec::new(),
        files: vec![
            wf(
                "destinations.json",
                "json",
                r#"
[
  {
    "Name": "s4-onprem-cloud-connector",
    "URL": "http://s4hana.virtual:44300",
    "ProxyType": "OnPremise",
    "Authentication": "PrincipalPropagation",
    "CloudConnectorLocationId": "EU_HQ",
    "Description": "SAP S/4HANA on-premise gateway via Cloud Connector"
  }
]
"#,
            ),
            wf(
                "xs-security.json",
                "json",
                r#"
{
  "xsappname": "erp-gateway",
  "tenant-mode": "dedicated",
  "scopes": [
    { "name": "$XSAPPNAME.ErpRead", "description": "Read SAP S/4HANA OData V4 APIs" }
  ],
  "role-templates": [
    { "name": "Viewer", "scope-references": ["$XSAPPNAME.ErpRead"] },
    { "name": "Admin", "scope-references": ["$XSAPPNAME.ErpRead"] }
  ]
}
"#,
            ),
            wf(
                "xs-app.json",
                "json",
                r#"
{
  "welcomeFile": "/index.html",
  "authenticationMethod": "route",
  "routes": [
    {
      "source": "^/erp/(.*)$",
      "target": "/sap/opu/odata4/dmo/$1",
      "destination": "s4-onprem-cloud-connector",
      "authenticationType": "xsuaa",
      "scope": "$XSAPPNAME.ErpRead"
    }
  ]
}
"#,
            ),
        ],
    }
}

fn mesh_approuter_cap_abap_starter() -> StarterTemplate {
    StarterTemplate {
        id: "mesh-approuter-cap-abap".to_owned(),
        runtime: RuntimeKind::Mesh,
        title: "Side-by-Side Extension: AppRouter → CAP → ABAP Cloud".to_owned(),
        subtitle: "End-to-end Virtual SAP Business AI Platform Mesh".to_owned(),
        description: "Trace a live request through OAuth 2.0 service on SAP platform, AppRouter (xs-app.json), Destination service, CAP Node.js handler, and ABAP Cloud RAP OData V4 (/DMO/FLIGHT). Switch personas between Admin, Viewer, and Anonymous to observe 200/403/401 enforcement.".to_owned(),
        default_file: "srv/cat-service.js".to_owned(),
        default_request: Some(StarterRequest {
            method: "GET".to_owned(),
            path: "/api/admin/getFlights(carrier='LH')".to_owned(),
            body: None,
        }),
        default_command: None,
        quick_endpoints: vec![
            QuickEndpoint {
                label: "Admin → CAP → ABAP /DMO/FLIGHT".to_owned(),
                method: "GET".to_owned(),
                path: "/api/admin/getFlights(carrier='LH')".to_owned(),
                body: None,
            },
            QuickEndpoint {
                label: "Viewer → CAP Books".to_owned(),
                method: "GET".to_owned(),
                path: "/api/Books?$top=3".to_owned(),
                body: None,
            },
        ],
        files: vec![
            wf(
                "xs-security.json",
                "json",
                r#"
{
  "xsappname": "bookshop-mesh",
  "tenant-mode": "dedicated",
  "scopes": [
    { "name": "$XSAPPNAME.Viewer", "description": "Read catalog" },
    { "name": "$XSAPPNAME.Admin", "description": "Access ABAP Cloud Flight RAP extension" }
  ],
  "role-templates": [
    { "name": "Viewer", "scope-references": ["$XSAPPNAME.Viewer"] },
    { "name": "Admin", "scope-references": ["$XSAPPNAME.Viewer", "$XSAPPNAME.Admin"] }
  ]
}
"#,
            ),
            wf(
                "xs-app.json",
                "json",
                r#"
{
  "welcomeFile": "/index.html",
  "authenticationMethod": "route",
  "routes": [
    {
      "source": "^/api/admin/(.*)$",
      "target": "/odata/v4/catalog/$1",
      "destination": "cap-bookshop",
      "authenticationType": "xsuaa",
      "scope": "$XSAPPNAME.Admin"
    },
    {
      "source": "^/api/(.*)$",
      "target": "/odata/v4/catalog/$1",
      "destination": "cap-bookshop",
      "authenticationType": "xsuaa",
      "scope": ["$XSAPPNAME.Viewer", "$XSAPPNAME.Admin"]
    }
  ]
}
"#,
            ),
            wf(
                "db/schema.cds",
                "cds",
                r#"
namespace my.bookshop;

entity Books {
  key ID : Integer;
  title  : String(111);
  stock  : Integer;
  price  : Decimal(9,2);
}
"#,
            ),
            wf(
                "srv/cat-service.cds",
                "cds",
                r#"
using { my.bookshop as my } from '../db/schema';

service CatalogService @(path: '/odata/v4/catalog') {
  entity Books as projection on my.Books;
  function getFlights(carrier: String) returns array of {
    CARRIER_ID : String;
    CONNECTION_ID : String;
    FLIGHT_DATE : String;
    PRICE : Decimal(9,2);
    CURRENCY_CODE : String;
  };
}
"#,
            ),
            wf(
                "srv/cat-service.js",
                "js",
                r#"
const cds = require('@sap/cds');

module.exports = cds.service.impl(async function() {
  this.on('getFlights', async (req) => {
    const abap = await cds.connect.to('abap-flight-rap');
    const carrier = req.data.carrier || 'LH';
    const flights = await abap.get(`/odata/v4/ZUI_FLIGHT/Flights?$filter=CARRIER_ID eq '${carrier}'&$top=5`);
    console.log(`Loaded ${flights.value.length} flight(s) from ABAP Cloud /DMO/FLIGHT for ${carrier}`);
    return flights.value;
  });
});
"#,
            ),
        ],
    }
}

fn mesh_python_ai_cap_starter() -> StarterTemplate {
    StarterTemplate {
        id: "mesh-python-ai-cap".to_owned(),
        runtime: RuntimeKind::Mesh,
        title: "Python AI Microservice → CAP OData V4 Mesh".to_owned(),
        subtitle: "Cross-runtime requests.get + SAP Generative AI Hub".to_owned(),
        description: "Invoke a Python AI service over the Virtual SAP Business AI Platform Mesh that fetches live catalog books from CAP OData V4 via requests.get and summarizes recommendations using SAP Generative AI Hub.".to_owned(),
        default_file: "main.py".to_owned(),
        default_request: Some(StarterRequest {
            method: "GET".to_owned(),
            path: "/ai/recommend".to_owned(),
            body: None,
        }),
        default_command: None,
        quick_endpoints: vec![QuickEndpoint {
            label: "Run Python AI → CAP Mesh".to_owned(),
            method: "GET".to_owned(),
            path: "/ai/recommend".to_owned(),
            body: None,
        }],
        files: vec![
            wf(
                "db/schema.cds",
                "cds",
                r#"
namespace my.bookshop;

entity Books {
  key ID : Integer;
  title  : String(111);
  descr  : String(500);
  stock  : Integer;
  price  : Decimal(9,2);
}
"#,
            ),
            wf(
                "srv/cat-service.cds",
                "cds",
                r#"
using { my.bookshop as my } from '../db/schema';

service CatalogService @(path: '/odata/v4/catalog') {
  entity Books as projection on my.Books;
}
"#,
            ),
            wf(
                "main.py",
                "python",
                r#"
import json
import requests
from gen_ai_hub.proxy.native.openai import chat

resp = requests.get("http://cap-bookshop/odata/v4/catalog/Books?$orderby=stock desc&$top=3")
books = resp.json().get("value", [])
titles = [f"{b['title']} (stock={b['stock']})" for b in books]

completion = chat.completions.create(
    model_name="gpt-4o",
    messages=[
        {"role": "system", "content": "Recommend a featured book from the CAP catalog."},
        {"role": "user", "content": "Top stocked books: " + ", ".join(titles)},
    ],
    temperature=0.0,
)

result = {
    "source": "Python SAP AI & HANA Runtime -> CAP OData V4",
    "catalogCount": len(books),
    "topBooks": titles,
    "recommendation": completion.choices[0].message.content,
}
print(json.dumps(result))
"#,
            ),
        ],
    }
}

fn cap_ai_orchestration_starter() -> StarterTemplate {
    let v_hana = deterministic_embedding(
        "SAP HANA Cloud Vector Engine REAL_VECTOR COSINE_SIMILARITY SQL embeddings",
    );
    let v_orch = deterministic_embedding(
        "SAP Generative AI Hub Orchestration PII masking content filtering grounding",
    );
    let v_cap = deterministic_embedding(
        "SAP Cloud Application Programming Model CAP OData V4 CQL Node.js clean core",
    );
    let csv = format!(
        "ID;title;content;embedding\n\
         1;SAP HANA Cloud Vector Engine;Store REAL_VECTOR embeddings and rank rows with COSINE_SIMILARITY in SQL.;{}\n\
         2;SAP Generative AI Hub Orchestration;Apply PII anonymization, content filtering, and grounding via @sap-ai-sdk/orchestration.;{}\n\
         3;CAP Clean Core Services;Build OData V4 services with CDS views, CQL queries, and cds.test() suites.;{}\n",
        serde_json::to_string(&v_hana).unwrap_or_else(|_| "[]".to_owned()),
        serde_json::to_string(&v_orch).unwrap_or_else(|_| "[]".to_owned()),
        serde_json::to_string(&v_cap).unwrap_or_else(|_| "[]".to_owned()),
    );

    StarterTemplate {
        id: "cap-ai-orchestration".to_owned(),
        runtime: RuntimeKind::Cap,
        title: "CAP + SAP AI SDK Orchestration & Vector Search".to_owned(),
        subtitle: "@sap-ai-sdk/orchestration PII masking, Vector(8) & cds.test()".to_owned(),
        description: "Combine SAP CAP CDS Vector(8) embeddings, @sap-ai-sdk/orchestration DPI PII masking, and a runnable cds.test() suite on SAP Business AI Platform.".to_owned(),
        default_file: "srv/ai-service.js".to_owned(),
        default_request: Some(StarterRequest {
            method: "POST".to_owned(),
            path: "/odata/v4/ai/askGrounded".to_owned(),
            body: Some(
                r#"{"customerEmail": "jane.doe@sap.example", "question": "How does SAP HANA Cloud Vector Engine compute COSINE_SIMILARITY?"}"#
                    .to_owned(),
            ),
        }),
        default_command: None,
        quick_endpoints: vec![
            QuickEndpoint {
                label: "Ask Grounded + PII Masking (POST)".to_owned(),
                method: "POST".to_owned(),
                path: "/odata/v4/ai/askGrounded".to_owned(),
                body: Some(
                    r#"{"customerEmail": "jane.doe@sap.example", "question": "How does SAP HANA Cloud Vector Engine compute COSINE_SIMILARITY?"}"#
                        .to_owned(),
                ),
            },
            QuickEndpoint {
                label: "Semantic Vector Search (GET)".to_owned(),
                method: "GET".to_owned(),
                path: "/odata/v4/ai/semanticSearch(query='hana vector cosine similarity')"
                    .to_owned(),
                body: None,
            },
        ],
        files: vec![
            wf(
                "db/schema.cds",
                "cds",
                r#"
namespace my.ai;

entity KnowledgeDocs {
  key ID    : Integer;
  title     : String(200) @assert.notNull;
  content   : String(1000);
  embedding : Vector(8);
}
"#,
            ),
            wf("db/data/my.ai-KnowledgeDocs.csv", "csv", &csv),
            wf(
                "srv/ai-service.cds",
                "cds",
                r#"
using { my.ai as ai } from '../db/schema';

service AiOrchestrationService @(path: '/odata/v4/ai') {
  entity KnowledgeDocs as projection on ai.KnowledgeDocs;

  action askGrounded(customerEmail: String, question: String) returns {
    content        : String;
    finishReason   : String;
    maskedTemplate : String;
    topDocument    : String;
    totalTokens    : Integer;
  };

  function semanticSearch(query: String) returns array of {
    ID    : Integer;
    title : String;
    score : Double;
  };
}
"#,
            ),
            wf(
                "srv/ai-service.js",
                "js",
                r#"
import cds from '@sap/cds';
import { OrchestrationClient, buildDpiMaskingProvider } from '@sap-ai-sdk/orchestration';
import { AzureOpenAiEmbeddingClient } from '@sap-ai-sdk/langchain';

export default class AiOrchestrationService extends cds.ApplicationService {
  async init() {
    const { KnowledgeDocs } = this.entities;
    const embedder = new AzureOpenAiEmbeddingClient({ modelName: 'text-embedding-3-small' });

    this.on('semanticSearch', async (req) => {
      const qvec = await embedder.embedQuery(req.data.query || '');
      const vecLiteral = JSON.stringify(qvec);
      return await SELECT.from(KnowledgeDocs)
        .columns('ID', 'title', `COSINE_SIMILARITY(embedding, ${vecLiteral}) as score`)
        .orderBy('score desc')
        .limit(2);
    });

    this.on('askGrounded', async (req) => {
      const qvec = await embedder.embedQuery(req.data.question || '');
      const vecLiteral = JSON.stringify(qvec);
      const hits = await SELECT.from(KnowledgeDocs)
        .columns('ID', 'title', 'content', `COSINE_SIMILARITY(embedding, ${vecLiteral}) as score`)
        .orderBy('score desc')
        .limit(1);
      const topDoc = hits[0] ? hits[0].title : 'SAP Business AI Platform';

      const client = new OrchestrationClient({
        llm: { model_name: 'gpt-4o' },
        templating: {
          template: [
            { role: 'system', content: 'Answer using grounded SAP Business AI Platform knowledge.' },
            { role: 'user', content: 'Customer {{?email}} asks ({{?doc}}): {{?question}}' }
          ]
        },
        masking: {
          masking_providers: [
            buildDpiMaskingProvider({
              method: 'anonymization',
              entities: [{ type: 'profile-email' }, { type: 'profile-phone' }]
            })
          ]
        },
        filtering: { threshold: 2 }
      });

      const res = await client.chatCompletion({
        inputParams: {
          email: req.data.customerEmail || 'user@sap.example',
          doc: topDoc,
          question: req.data.question || ''
        }
      });
      const usage = res.getTokenUsage();
      return {
        content: res.getContent(),
        finishReason: res.getFinishReason(),
        maskedTemplate: res.data.module_results.input_masking.data.masked_template,
        topDocument: topDoc,
        totalTokens: usage.total_tokens
      };
    });

    await super.init();
  }
}
"#,
            ),
            wf(
                "test/service.test.js",
                "js",
                r#"
const cds = require('@sap/cds');

describe('AiOrchestrationService', () => {
  const { GET, POST, expect } = cds.test();

  it('ranks SAP HANA Cloud Vector Engine highest for vector query', async () => {
    const res = await GET("/odata/v4/ai/semanticSearch(query='hana vector cosine similarity')");
    expect(res.status).to.equal(200);
    expect(res.data.value[0].title).to.equal('SAP HANA Cloud Vector Engine');
  });

  it('masks customer email PII via @sap-ai-sdk/orchestration', async () => {
    const res = await POST('/odata/v4/ai/askGrounded', {
      customerEmail: 'alice@sap.example',
      question: 'Explain SAP HANA Cloud Vector Engine COSINE_SIMILARITY'
    });
    expect(res.status).to.equal(200);
    expect(res.data.finishReason).to.equal('stop');
    expect(res.data.maskedTemplate).to.include('MASKED_EMAIL_1');
    expect(res.data.topDocument).to.equal('SAP HANA Cloud Vector Engine');
  });
});
"#,
            ),
        ],
    }
}

fn cap_fiori_elements_starter() -> StarterTemplate {
    StarterTemplate {
        id: "cap-fiori-elements".to_owned(),
        runtime: RuntimeKind::Cap,
        title: "CAP Fiori Elements V4 Annotations & CDS Views".to_owned(),
        subtitle: "@UI.HeaderInfo, @UI.LineItem, @UI.Facets & CDS view".to_owned(),
        description: "Expose a CAP Bookshop OData V4 service enriched with SAP Fiori Elements annotations (@UI.HeaderInfo, @UI.LineItem, @UI.Facets, @UI.SelectionFields), a calculated CDS view, and a Fiori V4 manifest.json.".to_owned(),
        default_file: "srv/catalog-service.cds".to_owned(),
        default_request: Some(StarterRequest {
            method: "GET".to_owned(),
            path: "/odata/v4/fiori-catalog/BookInventory?$orderby=inventoryValue desc".to_owned(),
            body: None,
        }),
        default_command: None,
        quick_endpoints: vec![
            QuickEndpoint {
                label: "BookInventory CDS View".to_owned(),
                method: "GET".to_owned(),
                path: "/odata/v4/fiori-catalog/BookInventory?$orderby=inventoryValue desc"
                    .to_owned(),
                body: None,
            },
            QuickEndpoint {
                label: "Books List Report".to_owned(),
                method: "GET".to_owned(),
                path: "/odata/v4/fiori-catalog/Books?$expand=author&$orderby=ID asc".to_owned(),
                body: None,
            },
            QuickEndpoint {
                label: "OData V4 $metadata".to_owned(),
                method: "GET".to_owned(),
                path: "/odata/v4/fiori-catalog/$metadata".to_owned(),
                body: None,
            },
        ],
        files: vec![
            wf(
                "db/schema.cds",
                "cds",
                r#"
namespace my.bookshop;
using { managed, Currency } from '@sap/cds/common';

entity Authors : managed {
  key ID  : Integer;
  name    : String(111) @assert.notNull;
  country : String(3);
  books   : Association to many Books on books.author = $self;
}

entity Books : managed {
  key ID   : Integer;
  title    : String(111) @assert.notNull;
  descr    : String(500);
  author   : Association to Authors;
  stock    : Integer default 0 @assert.range: [0, 10000];
  price    : Decimal(9,2);
  currency : Currency;
}

view BookInventory as select from Books {
  key ID,
  title,
  stock,
  price,
  price * stock as inventoryValue,
  case when stock > 100 then 'High' else 'Normal' end as stockTier,
  author.name as authorName,
  author.country as authorCountry
};
"#,
            ),
            wf(
                "srv/catalog-service.cds",
                "cds",
                r#"
using { my.bookshop as my } from '../db/schema';

service FioriCatalogService @(path: '/odata/v4/fiori-catalog') {
  entity Books as projection on my.Books;
  @readonly entity Authors as projection on my.Authors;
  @readonly entity BookInventory as projection on my.BookInventory;
}

annotate FioriCatalogService.Books with @(
  UI.HeaderInfo: {
    TypeName: 'Book',
    TypeNamePlural: 'Books',
    Title: { Value: title },
    Description: { Value: descr }
  },
  UI.SelectionFields: [ title, stock, price ],
  UI.LineItem: [
    { Value: ID, Label: 'ID' },
    { Value: title, Label: 'Title' },
    { Value: stock, Label: 'Stock' },
    { Value: price, Label: 'Price' }
  ],
  UI.FieldGroup#GeneralInfo: {
    Label: 'Book Details',
    Data: [
      { Value: title },
      { Value: descr },
      { Value: stock },
      { Value: price }
    ]
  },
  UI.Facets: [
    { $Type: 'UI.ReferenceFacet', Label: 'General Information', Target: '@UI.FieldGroup#GeneralInfo' }
  ]
);
"#,
            ),
            wf(
                "webapp/manifest.json",
                "json",
                r#"
{
  "_version": "1.65.0",
  "sap.app": {
    "id": "sap.platform.bookshop.fiori",
    "type": "application",
    "title": "Bookshop Fiori Elements on SAP Business AI Platform",
    "dataSources": {
      "mainService": {
        "uri": "/odata/v4/fiori-catalog/",
        "type": "OData",
        "settings": { "odataVersion": "4.0" }
      }
    }
  },
  "sap.ui5": {
    "models": {
      "": {
        "dataSource": "mainService",
        "settings": { "operationMode": "Server", "autoExpandSelect": true }
      }
    },
    "routing": {
      "targets": {
        "BooksList": {
          "type": "Component",
          "id": "BooksList",
          "name": "sap.fe.templates.ListReport",
          "options": { "settings": { "entitySet": "Books" } }
        },
        "BooksObjectPage": {
          "type": "Component",
          "id": "BooksObjectPage",
          "name": "sap.fe.templates.ObjectPage",
          "options": { "settings": { "entitySet": "Books" } }
        }
      }
    }
  }
}
"#,
            ),
        ],
    }
}

fn python_hana_knowledge_graph_starter() -> StarterTemplate {
    let ipynb = json!({
        "nbformat": 4,
        "nbformat_minor": 5,
        "metadata": {
            "kernelspec": { "display_name": "SAP Business AI Platform Python 3", "language": "python", "name": "python3" }
        },
        "cells": [
            {
                "id": "kg-intro",
                "cell_type": "markdown",
                "source": [
                    "# SAP HANA Cloud Knowledge Graph Engine + Vector Hybrid Query\n",
                    "Run SPARQL 1.1 `INSERT DATA`, query RDF triples via `SPARQL_TABLE(...)`, and combine results with SAP HANA Cloud Vector Engine `COSINE_SIMILARITY`."
                ]
            },
            {
                "id": "kg-insert",
                "cell_type": "code",
                "source": [
                    "from hdbcli import dbapi\n",
                    "\n",
                    "conn = dbapi.connect(address='sandbox.hana.cloud.sap.internal', port=443)\n",
                    "cur = conn.cursor()\n",
                    "cur.execute(\n",
                    "    \"CALL SYS.SPARQL_EXECUTE(\"\n",
                    "    \"'PREFIX sap: <http://sap.example/ns#> \"\n",
                    "    \"INSERT DATA { \"\n",
                    "    \"<http://sap.example/book/401> a sap:Book ; \"\n",
                    "    \"sap:title \\\"SAP HANA Cloud Multi-Model Architecture\\\" ; \"\n",
                    "    \"sap:price 54.0 ; \"\n",
                    "    \"sap:stock 40 . \"\n",
                    "    \"}', '', ?, ?)\"\n",
                    ")\n",
                    "print('Inserted RDF triples:', cur.rowcount)\n"
                ]
            },
            {
                "id": "kg-sparql-table",
                "cell_type": "code",
                "source": [
                    "import pandas as pd\n",
                    "\n",
                    "sparql = (\n",
                    "    'PREFIX sap: <http://sap.example/ns#> '\n",
                    "    'SELECT DISTINCT ?title ?price ?authorName WHERE { '\n",
                    "    '  ?b a sap:Book . '\n",
                    "    '  ?b sap:title ?title . '\n",
                    "    '  ?b sap:price ?price . '\n",
                    "    '  OPTIONAL { ?b sap:authoredBy ?a . ?a sap:name ?authorName . } '\n",
                    "    '}'\n",
                    ")\n",
                    "cur.execute('SELECT title, price, authorName FROM SPARQL_TABLE(?) ORDER BY price DESC LIMIT 5', (sparql,))\n",
                    "kg_rows = cur.fetchall()\n",
                    "kg_df = pd.DataFrame([\n",
                    "    {'TITLE': r[0], 'PRICE': r[1], 'AUTHOR': r[2] or 'SAP Press'}\n",
                    "    for r in kg_rows\n",
                    "])\n",
                    "kg_df\n"
                ]
            },
            {
                "id": "kg-hybrid-vector",
                "cell_type": "code",
                "source": [
                    "import json\n",
                    "from gen_ai_hub.proxy.native.openai import embeddings\n",
                    "\n",
                    "query = 'SAP HANA Cloud Vector Engine COSINE_SIMILARITY knowledge graph'\n",
                    "qvec = embeddings.create(model_name='text-embedding-3-small', input=query).data[0].embedding\n",
                    "cur.execute(\n",
                    "    'SELECT TITLE, COSINE_SIMILARITY(EMBEDDING, TO_REAL_VECTOR(?)) AS SCORE '\n",
                    "    'FROM SAP_DOCS_VECTORS ORDER BY SCORE DESC LIMIT 4',\n",
                    "    (json.dumps(qvec),),\n",
                    ")\n",
                    "vec_hits = cur.fetchall()\n",
                    "print('Hybrid KG + Vector top match:', vec_hits[0][0], round(vec_hits[0][1], 3))\n",
                    "plot_bar(\n",
                    "    'SAP HANA Cloud Vector Similarity Scores',\n",
                    "    [r[0] for r in vec_hits],\n",
                    "    [round(float(r[1]), 3) for r in vec_hits],\n",
                    "    x_label='Document',\n",
                    "    y_label='Cosine Similarity'\n",
                    ")\n"
                ]
            }
        ]
    });

    StarterTemplate {
        id: "python-hana-knowledge-graph".to_owned(),
        runtime: RuntimeKind::Python,
        title: "SAP HANA Cloud Knowledge Graph + Vector Notebook".to_owned(),
        subtitle: "SPARQL 1.1 INSERT DATA, SPARQL_TABLE & COSINE_SIMILARITY".to_owned(),
        description: "Interactive Jupyter notebook executing SPARQL 1.1 RDF inserts, SPARQL_TABLE SQL queries, and hybrid SAP HANA Cloud Vector Engine COSINE_SIMILARITY search.".to_owned(),
        default_file: "notebook.ipynb".to_owned(),
        default_request: None,
        default_command: None,
        quick_endpoints: Vec::new(),
        files: vec![wf(
            "notebook.ipynb",
            "json",
            &serde_json::to_string_pretty(&ipynb).unwrap_or_else(|_| "{}".to_owned()),
        )],
    }
}

fn python_code_based_agents_starter() -> StarterTemplate {
    let ipynb = json!({
        "nbformat": 4,
        "nbformat_minor": 5,
        "metadata": {
            "kernelspec": { "display_name": "SAP Business AI Platform Python 3", "language": "python", "name": "python3" }
        },
        "cells": [
            {
                "id": "agents-intro",
                "cell_type": "markdown",
                "source": [
                    "# Code-Based AI Agents on SAP Business AI Platform\n",
                    "Build multi-agent workflows with CrewAI `@tool`, LangGraph `StateGraph`, SAP RPT-1 tabular prediction, and A2A `AgentCard` discovery."
                ]
            },
            {
                "id": "agents-crewai",
                "cell_type": "code",
                "source": [
                    "from crewai import Agent, Task, Crew\n",
                    "from crewai.tools import tool\n",
                    "from hdbcli import dbapi\n",
                    "\n",
                    "@tool\n",
                    "def lookup_flight_price(carrier):\n",
                    "    conn = dbapi.connect()\n",
                    "    cur = conn.cursor()\n",
                    "    cur.execute('SELECT CONNECTION_ID, PRICE FROM /DMO/FLIGHT WHERE CARRIER_ID = ? ORDER BY PRICE DESC LIMIT 1', (carrier,))\n",
                    "    row = cur.fetchone()\n",
                    "    return f'Carrier {carrier} flight {row[0]} costs {row[1]} EUR'\n",
                    "\n",
                    "analyst = Agent(\n",
                    "    role='SAP Flight Analyst',\n",
                    "    goal='Inspect live /DMO/FLIGHT routes in SAP HANA Cloud',\n",
                    "    backstory='Enterprise analyst on SAP Business AI Platform',\n",
                    "    tools=[lookup_flight_price],\n",
                    ")\n",
                    "task = Task(description='Lookup top flight for {carrier}', expected_output='Price summary', agent=analyst)\n",
                    "crew = Crew(agents=[analyst], tasks=[task], verbose=True)\n",
                    "crew_result = crew.kickoff(inputs={'carrier': 'LH'})\n",
                    "print('CREW_OUTPUT:', crew_result.raw)\n"
                ]
            },
            {
                "id": "agents-langgraph",
                "cell_type": "code",
                "source": [
                    "from langgraph.graph import StateGraph, END\n",
                    "\n",
                    "def classify(state):\n",
                    "    route = 'vector' if 'vector' in state['query'].lower() else 'sql'\n",
                    "    return {'route': route, 'steps': state['steps'] + ['classify']}\n",
                    "\n",
                    "def handle_vector(state):\n",
                    "    return {'answer': 'Routed to SAP HANA Cloud Vector Engine', 'steps': state['steps'] + ['vector']}\n",
                    "\n",
                    "def handle_sql(state):\n",
                    "    return {'answer': 'Routed to SAP HANA Cloud SQL', 'steps': state['steps'] + ['sql']}\n",
                    "\n",
                    "sg = StateGraph(dict)\n",
                    "sg.add_node('classify', classify)\n",
                    "sg.add_node('vector', handle_vector)\n",
                    "sg.add_node('sql', handle_sql)\n",
                    "sg.set_entry_point('classify')\n",
                    "sg.add_conditional_edges('classify', lambda s: s['route'], {'vector': 'vector', 'sql': 'sql'})\n",
                    "sg.add_edge('vector', END)\n",
                    "sg.add_edge('sql', END)\n",
                    "app = sg.compile()\n",
                    "out = app.invoke({'query': 'Use Vector similarity search', 'steps': []})\n",
                    "print('LANGGRAPH:', out['answer'], '->', ' -> '.join(out['steps']))\n"
                ]
            },
            {
                "id": "agents-rpt1-a2a",
                "cell_type": "code",
                "source": [
                    "import json\n",
                    "from sap_rpt_1 import RPT1Client\n",
                    "from a2a import AgentCard, AgentSkill\n",
                    "\n",
                    "rpt = RPT1Client(model_name='sap-rpt-1-small')\n",
                    "pred = rpt.predict(\n",
                    "    table=[\n",
                    "        {'CARRIER': 'LH', 'SEATS': 330, 'REGION': 'EUROPE'},\n",
                    "        {'CARRIER': 'LH', 'SEATS': 320, 'REGION': 'EUROPE'},\n",
                    "        {'CARRIER': 'SQ', 'SEATS': 380, 'REGION': 'APAC'},\n",
                    "        {'CARRIER': 'SQ', 'SEATS': 390, 'REGION': 'APAC'},\n",
                    "    ],\n",
                    "    target_column='REGION',\n",
                    "    rows=[{'CARRIER': 'LH', 'SEATS': 325}, {'CARRIER': 'SQ', 'SEATS': 385}],\n",
                    ")\n",
                    "print('RPT1_PREDICTIONS:', [p['REGION'] for p in pred.predictions])\n",
                    "\n",
                    "card = AgentCard(\n",
                    "    name='SAP Flight Concierge',\n",
                    "    description='Multi-agent flight analyst on SAP Business AI Platform',\n",
                    "    url='https://flight-agent.sandbox.sap.internal/a2a',\n",
                    "    skills=[AgentSkill(id='flight-price', name='Flight Price', description='Lookup flight prices', tags=['hana', 'crewai'])],\n",
                    ")\n",
                    "print('A2A_CARD:', card.to_well_known_json())\n",
                    "pred.to_dataframe()\n"
                ]
            }
        ]
    });

    StarterTemplate {
        id: "python-code-based-agents".to_owned(),
        runtime: RuntimeKind::Python,
        title: "Code-Based AI Agents: CrewAI, LangGraph, RPT-1 & A2A".to_owned(),
        subtitle: "CrewAI @tool, LangGraph StateGraph, SAP RPT-1 & AgentCard".to_owned(),
        description: "Interactive Jupyter notebook demonstrating CrewAI tool execution on SAP HANA Cloud, LangGraph conditional routing, SAP RPT-1 tabular prediction, and A2A AgentCard metadata.".to_owned(),
        default_file: "notebook.ipynb".to_owned(),
        default_request: None,
        default_command: None,
        quick_endpoints: Vec::new(),
        files: vec![wf(
            "notebook.ipynb",
            "json",
            &serde_json::to_string_pretty(&ipynb).unwrap_or_else(|_| "{}".to_owned()),
        )],
    }
}

fn python_hana_ml_eda_starter() -> StarterTemplate {
    let ipynb = json!({
        "nbformat": 4,
        "nbformat_minor": 5,
        "metadata": {
            "kernelspec": { "display_name": "SAP Business AI Platform Python 3", "language": "python", "name": "python3" }
        },
        "cells": [
            {
                "id": "ml-intro",
                "cell_type": "markdown",
                "source": [
                    "# SAP HANA Cloud ML EDA & PAL Classification Notebook\n",
                    "Profile `/DMO/FLIGHT` with `UnifiedReport`, partition customer data with `train_test_split`, train `RDTClassifier`, and render feature importances as an interactive chart."
                ]
            },
            {
                "id": "ml-unified-report",
                "cell_type": "code",
                "source": [
                    "from hana_ml import dataframe\n",
                    "from hana_ml.visualizers.unified_report import UnifiedReport\n",
                    "\n",
                    "cc = dataframe.ConnectionContext(address='sandbox.hana.cloud.sap.internal', port=443)\n",
                    "flights = cc.table('/DMO/FLIGHT')\n",
                    "report = UnifiedReport(flights).build()\n",
                    "print('Profiled columns:', len(report.summary()))\n",
                    "report.summary()\n"
                ]
            },
            {
                "id": "ml-pal-rdt",
                "cell_type": "code",
                "source": [
                    "import pandas as pd\n",
                    "from hana_ml.algorithms.pal.partition import train_test_split\n",
                    "from hana_ml.algorithms.pal.trees import RDTClassifier\n",
                    "\n",
                    "customers = pd.DataFrame({\n",
                    "    'ID': [1, 2, 3, 4, 5, 6, 7, 8, 9, 10],\n",
                    "    'SPEND': [12.0, 18.0, 82.0, 96.0, 15.0, 90.0, 20.0, 94.0, 14.0, 88.0],\n",
                    "    'VISITS': [1, 2, 9, 12, 2, 10, 3, 11, 1, 9],\n",
                    "    'TENURE_MO': [3, 5, 24, 36, 4, 30, 6, 28, 2, 26],\n",
                    "    'TIER': ['STD', 'STD', 'VIP', 'VIP', 'STD', 'VIP', 'STD', 'VIP', 'STD', 'VIP'],\n",
                    "})\n",
                    "train_df, test_df = train_test_split(customers, training_percentage=0.7, random_seed=42)\n",
                    "rdt = RDTClassifier(n_estimators=5, max_depth=3, random_seed=42)\n",
                    "rdt.fit(train_df, features=['SPEND', 'VISITS', 'TENURE_MO'], label='TIER')\n",
                    "acc = rdt.score(test_df, features=['SPEND', 'VISITS', 'TENURE_MO'], label='TIER')\n",
                    "print('RDTClassifier test accuracy:', acc)\n",
                    "fi = rdt.feature_importances()\n",
                    "fi\n"
                ]
            },
            {
                "id": "ml-fi-chart",
                "cell_type": "code",
                "source": [
                    "fi.to_chart()\n"
                ]
            }
        ]
    });

    StarterTemplate {
        id: "python-hana-ml-eda".to_owned(),
        runtime: RuntimeKind::Python,
        title: "SAP HANA Cloud ML EDA & PAL Tree Classification".to_owned(),
        subtitle: "UnifiedReport, train_test_split, RDTClassifier & SVG chart".to_owned(),
        description: "Interactive Jupyter notebook running hana_ml UnifiedReport profiling, PAL train_test_split, RDTClassifier training/scoring, and feature-importance chart visualization.".to_owned(),
        default_file: "notebook.ipynb".to_owned(),
        default_request: None,
        default_command: None,
        quick_endpoints: Vec::new(),
        files: vec![wf(
            "notebook.ipynb",
            "json",
            &serde_json::to_string_pretty(&ipynb).unwrap_or_else(|_| "{}".to_owned()),
        )],
    }
}

fn platform_cli_cis_kyma_starter() -> StarterTemplate {
    StarterTemplate {
        id: "platform-cli-cis-kyma".to_owned(),
        runtime: RuntimeKind::Platform,
        title: "Interactive CLI: btp/jq, CIS REST, Kyma, Event Mesh & HANA".to_owned(),
        subtitle: "btp --format json | jq, curl CIS, kubectl, aem & hana-cli".to_owned(),
        description: "Run an interactive multi-tool terminal session on SAP Business AI Platform combining btp CLI JSON piped to jq, SAP Cloud Management service on SAP platform (CIS) REST API calls via curl, Kyma runtime on SAP platform kubectl manifests, SAP Integration Suite, advanced event mesh publish, and hana-cli.".to_owned(),
        default_file: "kyma-agent.yaml".to_owned(),
        default_request: None,
        default_command: Some(
            "btp --format json list accounts/subaccount | jq -r '.subaccounts[] | .displayName' && curl -s https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/globalAccount | jq -r '.guid' && kubectl apply -f kyma-agent.yaml && aem publish sap/s4/order/created '{\"orderId\":42}' && hana-cli tables"
                .to_owned(),
        ),
        quick_endpoints: Vec::new(),
        files: vec![
            wf(
                "kyma-agent.yaml",
                "yaml",
                r#"
apiVersion: apps/v1
kind: Deployment
metadata:
  name: kyma-ai-agent
  namespace: ai-agents
spec:
  replicas: 2
  template:
    spec:
      containers:
        - name: kyma-ai-agent
          image: ghcr.io/sap-samples/kyma-ai-agent:v0.2
---
apiVersion: v1
kind: Service
metadata:
  name: kyma-ai-agent
  namespace: ai-agents
spec:
  type: ClusterIP
  selector:
    app: kyma-ai-agent
  ports:
    - port: 8080
      targetPort: 8080
---
apiVersion: gateway.kyma-project.io/v1beta1
kind: APIRule
metadata:
  name: kyma-ai-agent-api
  namespace: ai-agents
spec:
  gateway: kyma-system/kyma-gateway
  host: kyma-ai-agent
  service:
    name: kyma-ai-agent
    port: 8080
  rules:
    - path: /.*
      methods: ["GET", "POST"]
      accessStrategies:
        - handler: jwt
---
apiVersion: services.cloud.sap.com/v1
kind: ServiceBinding
metadata:
  name: kyma-ai-agent-xsuaa
  namespace: ai-agents
spec:
  serviceInstanceName: bookshop-xsuaa
  secretName: kyma-ai-agent-xsuaa-secret
"#,
            ),
        ],
    }
}
