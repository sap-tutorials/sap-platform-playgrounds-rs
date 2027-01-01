//! Curated educational starter templates for all 4 runtimes (`cap`, `python`, `platform`, `mesh`)
//! using approved **SAP Business AI Platform** naming.

use sap_playground_core::{RuntimeKind, WorkspaceFile};
use serde::{Deserialize, Serialize};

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
        python_hana_rag_starter(),
        python_hana_ml_starter(),
        platform_mta_security_starter(),
        platform_onprem_connector_starter(),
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
