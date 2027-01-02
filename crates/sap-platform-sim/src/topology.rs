//! Live in-memory SAP Business AI Platform account topology, runtime state,
//! and synthetic `VCAP_SERVICES` / `VCAP_APPLICATION` generator.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Maps technical Cloud Foundry / service broker offering names to approved
/// Tranche 1 & 2 SAP Business AI Platform service display names.
pub fn service_display_name(offering: &str) -> String {
    match offering.trim().to_ascii_lowercase().as_str() {
        "xsuaa" | "uaa" | "oauth2" => "OAuth 2.0 service on SAP platform".to_owned(),
        "hana" | "hana-cloud" => "SAP HANA Cloud".to_owned(),
        "postgresql-db" | "postgresql" => "PostgreSQL service on SAP platform".to_owned(),
        "objectstore" | "object-store" => "Object Store service on SAP platform".to_owned(),
        "application-logs" | "app-logs" => {
            "SAP Application Logging service on SAP platform".to_owned()
        }
        "alert-notification" | "ans" => "SAP alert notification service on SAP platform".to_owned(),
        "destination" => "Destination service on SAP platform".to_owned(),
        "connectivity" => "Connectivity service on SAP platform".to_owned(),
        "credstore" => "SAP Credential Store".to_owned(),
        "enterprise-messaging" | "event-mesh" => "SAP Event Mesh".to_owned(),
        "cloudfoundry-runtime" => "Cloud Foundry runtime on SAP platform".to_owned(),
        "kyma-runtime" => "Kyma runtime on SAP platform".to_owned(),
        "cis" | "cis-local" | "cloud-management" => {
            "SAP Cloud Management service on SAP platform".to_owned()
        }
        "mcp-server" => "MCP server for SAP platform".to_owned(),
        "html5-apps-repo" => "HTML5 Application Repository service".to_owned(),
        other => format!("{other} service on SAP platform"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalAccount {
    pub id: String,
    pub name: String,
    pub display_name: String,
    pub commercial_model: String,
    pub region_host: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Directory {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub subaccount_ids: Vec<String>,
}

impl Directory {
    /// Returns the canonical CIS GUID for this directory (preserving UUID `id` if already a GUID).
    pub fn guid(&self) -> String {
        if looks_like_uuid(&self.id) {
            self.id.clone()
        } else {
            deterministic_uuid(&format!("directory:{}:{}", self.id, self.name))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entitlement {
    pub service_name: String,
    pub service_display_name: String,
    pub plan: String,
    pub quota: u32,
    pub assigned: u32,
    pub used: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfApp {
    pub name: String,
    pub state: String,
    pub instances: u32,
    pub memory_mb: u32,
    pub disk_mb: u32,
    pub buildpack: String,
    #[serde(default)]
    pub routes: Vec<String>,
    #[serde(default)]
    pub bound_services: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub logs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfServiceInstance {
    pub name: String,
    pub service: String,
    pub display_name: String,
    pub plan: String,
    pub status: String,
    #[serde(default)]
    pub bound_apps: Vec<String>,
    #[serde(default)]
    pub parameters: serde_json::Value,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapped_org: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mapped_space: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfServiceBinding {
    pub app_name: String,
    pub service_instance: String,
    pub binding_name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfServiceKey {
    pub service_instance: String,
    pub key_name: String,
    pub credentials: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfRoute {
    pub host: String,
    pub domain: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default)]
    pub apps: Vec<String>,
}

impl CfRoute {
    pub fn full_url(&self) -> String {
        match &self.path {
            Some(p) if !p.is_empty() => format!(
                "{}.{}/{}",
                self.host,
                self.domain,
                p.trim_start_matches('/')
            ),
            _ => format!("{}.{}", self.host, self.domain),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfSpace {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub apps: Vec<CfApp>,
    #[serde(default)]
    pub service_instances: Vec<CfServiceInstance>,
    #[serde(default)]
    pub service_bindings: Vec<CfServiceBinding>,
    #[serde(default)]
    pub service_keys: Vec<CfServiceKey>,
    #[serde(default)]
    pub routes: Vec<CfRoute>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CfOrg {
    pub id: String,
    pub name: String,
    pub api_endpoint: String,
    #[serde(default)]
    pub spaces: Vec<CfSpace>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KymaDeployment {
    pub name: String,
    pub image: String,
    pub replicas: u32,
    pub ready_replicas: u32,
    pub status: String,
    #[serde(default)]
    pub logs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KymaService {
    pub name: String,
    pub service_type: String,
    pub cluster_ip: String,
    pub port: u16,
    pub target_port: u16,
    #[serde(default)]
    pub selector: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KymaApiRule {
    pub name: String,
    pub host: String,
    pub service_name: String,
    pub service_port: u16,
    #[serde(default)]
    pub gateway: String,
    #[serde(default)]
    pub methods: Vec<String>,
    #[serde(default)]
    pub access_strategy: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KymaServiceBinding {
    pub name: String,
    pub service_instance: String,
    pub secret_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KymaNamespace {
    pub name: String,
    #[serde(default)]
    pub deployments: Vec<KymaDeployment>,
    #[serde(default)]
    pub services: Vec<KymaService>,
    #[serde(default)]
    pub api_rules: Vec<KymaApiRule>,
    #[serde(default)]
    pub service_bindings: Vec<KymaServiceBinding>,
}

/// Deterministic UUID-v4-shaped identifier (zero OS randomness, WASM-safe).
pub fn deterministic_uuid(seed: &str) -> String {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
    for (idx, b) in seed.bytes().enumerate() {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(0x0100_0000_01b3);
        h2 ^= u64::from(b).wrapping_add(idx as u64);
        h2 = h2.wrapping_mul(0x0100_0000_01b3);
    }
    let a = (h1 >> 32) as u32;
    let b = ((h1 >> 16) & 0xffff) as u16;
    let c = (h1 & 0x0fff) as u16 | 0x4000;
    let d = ((h2 >> 48) & 0x3fff) as u16 | 0x8000;
    let e = h2 & 0x0000_ffff_ffff_ffff;
    format!("{a:08x}-{b:04x}-{c:04x}-{d:04x}-{e:012x}")
}

fn looks_like_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() == 36
        && bytes[8] == b'-'
        && bytes[13] == b'-'
        && bytes[18] == b'-'
        && bytes[23] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| matches!(i, 8 | 13 | 18 | 23) || b.is_ascii_hexdigit())
}

impl Subaccount {
    /// Returns the canonical CIS GUID for this subaccount (preserving UUID `id` if already a GUID).
    pub fn guid(&self) -> String {
        if looks_like_uuid(&self.id) {
            self.id.clone()
        } else {
            deterministic_uuid(&format!("subaccount:{}:{}", self.id, self.subdomain))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleCollectionRecord {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub is_read_only: bool,
    #[serde(default)]
    pub roles: Vec<String>,
    #[serde(default)]
    pub users: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Subaccount {
    pub id: String,
    pub name: String,
    pub display_name: String,
    pub region: String,
    pub subdomain: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory_id: Option<String>,
    #[serde(default)]
    pub entitlements: Vec<Entitlement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cf_org: Option<CfOrg>,
    #[serde(default)]
    pub kyma_namespaces: Vec<KymaNamespace>,
    #[serde(default)]
    pub role_collections: Vec<RoleCollectionRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DestinationEntry {
    pub name: String,
    pub url: String,
    #[serde(default = "default_http_type")]
    pub destination_type: String,
    #[serde(default = "default_internet_proxy")]
    pub proxy_type: String,
    #[serde(default = "default_no_auth")]
    pub authentication: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_connector_location_id: Option<String>,
    #[serde(default)]
    pub properties: BTreeMap<String, String>,
}

fn default_http_type() -> String {
    "HTTP".to_owned()
}

fn default_internet_proxy() -> String {
    "Internet".to_owned()
}

fn default_no_auth() -> String {
    "NoAuthentication".to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudConnectorMapping {
    pub virtual_host: String,
    pub virtual_port: u16,
    pub internal_host: String,
    pub internal_port: u16,
    pub protocol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location_id: Option<String>,
    pub description: String,
    #[serde(default)]
    pub accessible_resources: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventMeshTopic {
    pub topic: String,
    pub namespace: String,
    #[serde(default)]
    pub subscribers: Vec<String>,
    pub published_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CredStoreEntry {
    pub namespace: String,
    pub name: String,
    pub kind: String,
    pub value_preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogEntry {
    pub seq: usize,
    pub timestamp: String,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub outcome: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliTargetState {
    pub logged_in_btp: bool,
    pub logged_in_cf: bool,
    pub user: String,
    pub global_account_id: String,
    pub subaccount_id: String,
    pub cf_org: String,
    pub cf_space: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlatformTopology {
    pub global_account: GlobalAccount,
    #[serde(default)]
    pub directories: Vec<Directory>,
    #[serde(default)]
    pub subaccounts: Vec<Subaccount>,
    #[serde(default)]
    pub destinations: Vec<DestinationEntry>,
    #[serde(default)]
    pub cloud_connector_mappings: Vec<CloudConnectorMapping>,
    #[serde(default)]
    pub event_mesh_topics: Vec<EventMeshTopic>,
    #[serde(default)]
    pub credstore_entries: Vec<CredStoreEntry>,
    #[serde(default)]
    pub audit_log: Vec<AuditLogEntry>,
    pub target: CliTargetState,
}

impl Default for PlatformTopology {
    fn default() -> Self {
        default_topology()
    }
}

/// Returns a pre-seeded SAP Business AI Platform developer sandbox topology.
pub fn default_topology() -> PlatformTopology {
    let entitlements = vec![
        Entitlement {
            service_name: "hana".to_owned(),
            service_display_name: service_display_name("hana"),
            plan: "hdi-shared".to_owned(),
            quota: 10,
            assigned: 10,
            used: 1,
        },
        Entitlement {
            service_name: "hana-cloud".to_owned(),
            service_display_name: service_display_name("hana-cloud"),
            plan: "hana".to_owned(),
            quota: 2,
            assigned: 2,
            used: 0,
        },
        Entitlement {
            service_name: "xsuaa".to_owned(),
            service_display_name: service_display_name("xsuaa"),
            plan: "application".to_owned(),
            quota: 20,
            assigned: 20,
            used: 1,
        },
        Entitlement {
            service_name: "destination".to_owned(),
            service_display_name: service_display_name("destination"),
            plan: "lite".to_owned(),
            quota: 10,
            assigned: 10,
            used: 1,
        },
        Entitlement {
            service_name: "credstore".to_owned(),
            service_display_name: service_display_name("credstore"),
            plan: "standard".to_owned(),
            quota: 5,
            assigned: 5,
            used: 1,
        },
        Entitlement {
            service_name: "event-mesh".to_owned(),
            service_display_name: service_display_name("event-mesh"),
            plan: "default".to_owned(),
            quota: 5,
            assigned: 5,
            used: 1,
        },
        Entitlement {
            service_name: "postgresql-db".to_owned(),
            service_display_name: service_display_name("postgresql-db"),
            plan: "development".to_owned(),
            quota: 4,
            assigned: 4,
            used: 0,
        },
        Entitlement {
            service_name: "objectstore".to_owned(),
            service_display_name: service_display_name("objectstore"),
            plan: "standard".to_owned(),
            quota: 4,
            assigned: 4,
            used: 0,
        },
        Entitlement {
            service_name: "application-logs".to_owned(),
            service_display_name: service_display_name("application-logs"),
            plan: "lite".to_owned(),
            quota: 5,
            assigned: 5,
            used: 0,
        },
        Entitlement {
            service_name: "alert-notification".to_owned(),
            service_display_name: service_display_name("alert-notification"),
            plan: "standard".to_owned(),
            quota: 3,
            assigned: 3,
            used: 0,
        },
        Entitlement {
            service_name: "cloudfoundry-runtime".to_owned(),
            service_display_name: service_display_name("cloudfoundry-runtime"),
            plan: "MEMORY".to_owned(),
            quota: 16,
            assigned: 16,
            used: 2,
        },
        Entitlement {
            service_name: "kyma-runtime".to_owned(),
            service_display_name: service_display_name("kyma-runtime"),
            plan: "trial".to_owned(),
            quota: 1,
            assigned: 1,
            used: 1,
        },
    ];

    let service_instances = vec![
        CfServiceInstance {
            name: "bookshop-hana".to_owned(),
            service: "hana".to_owned(),
            display_name: service_display_name("hana"),
            plan: "hdi-shared".to_owned(),
            status: "create succeeded".to_owned(),
            bound_apps: vec!["bookshop-srv".to_owned()],
            parameters: serde_json::json!({}),
            tags: vec!["hana".to_owned(), "database".to_owned()],
            mapped_org: None,
            mapped_space: None,
        },
        CfServiceInstance {
            name: "bookshop-xsuaa".to_owned(),
            service: "xsuaa".to_owned(),
            display_name: service_display_name("xsuaa"),
            plan: "application".to_owned(),
            status: "create succeeded".to_owned(),
            bound_apps: vec!["bookshop-srv".to_owned(), "bookshop-approuter".to_owned()],
            parameters: serde_json::json!({ "xsappname": "bookshop-app", "tenant-mode": "dedicated" }),
            tags: vec!["xsuaa".to_owned(), "oauth2".to_owned()],
            mapped_org: None,
            mapped_space: None,
        },
        CfServiceInstance {
            name: "bookshop-destination".to_owned(),
            service: "destination".to_owned(),
            display_name: service_display_name("destination"),
            plan: "lite".to_owned(),
            status: "create succeeded".to_owned(),
            bound_apps: vec!["bookshop-srv".to_owned(), "bookshop-approuter".to_owned()],
            parameters: serde_json::json!({}),
            tags: vec!["destination".to_owned()],
            mapped_org: None,
            mapped_space: None,
        },
        CfServiceInstance {
            name: "bookshop-credstore".to_owned(),
            service: "credstore".to_owned(),
            display_name: service_display_name("credstore"),
            plan: "standard".to_owned(),
            status: "create succeeded".to_owned(),
            bound_apps: vec!["bookshop-srv".to_owned()],
            parameters: serde_json::json!({}),
            tags: vec!["credstore".to_owned(), "security".to_owned()],
            mapped_org: None,
            mapped_space: None,
        },
        CfServiceInstance {
            name: "bookshop-event-mesh".to_owned(),
            service: "event-mesh".to_owned(),
            display_name: service_display_name("event-mesh"),
            plan: "default".to_owned(),
            status: "create succeeded".to_owned(),
            bound_apps: vec!["bookshop-srv".to_owned()],
            parameters: serde_json::json!({ "emname": "bookshop-mesh", "namespace": "sap/bookshop/v1" }),
            tags: vec!["event-mesh".to_owned(), "messaging".to_owned()],
            mapped_org: None,
            mapped_space: None,
        },
    ];

    let service_bindings = vec![
        CfServiceBinding {
            app_name: "bookshop-srv".to_owned(),
            service_instance: "bookshop-hana".to_owned(),
            binding_name: "bookshop-srv-hana".to_owned(),
        },
        CfServiceBinding {
            app_name: "bookshop-srv".to_owned(),
            service_instance: "bookshop-xsuaa".to_owned(),
            binding_name: "bookshop-srv-xsuaa".to_owned(),
        },
        CfServiceBinding {
            app_name: "bookshop-srv".to_owned(),
            service_instance: "bookshop-destination".to_owned(),
            binding_name: "bookshop-srv-destination".to_owned(),
        },
        CfServiceBinding {
            app_name: "bookshop-srv".to_owned(),
            service_instance: "bookshop-credstore".to_owned(),
            binding_name: "bookshop-srv-credstore".to_owned(),
        },
        CfServiceBinding {
            app_name: "bookshop-srv".to_owned(),
            service_instance: "bookshop-event-mesh".to_owned(),
            binding_name: "bookshop-srv-event-mesh".to_owned(),
        },
        CfServiceBinding {
            app_name: "bookshop-approuter".to_owned(),
            service_instance: "bookshop-xsuaa".to_owned(),
            binding_name: "bookshop-approuter-xsuaa".to_owned(),
        },
        CfServiceBinding {
            app_name: "bookshop-approuter".to_owned(),
            service_instance: "bookshop-destination".to_owned(),
            binding_name: "bookshop-approuter-destination".to_owned(),
        },
    ];

    let apps = vec![
        CfApp {
            name: "bookshop-srv".to_owned(),
            state: "STARTED".to_owned(),
            instances: 1,
            memory_mb: 512,
            disk_mb: 1024,
            buildpack: "nodejs_buildpack".to_owned(),
            routes: vec!["dev-sandbox-bookshop-srv.cfapps.eu10.hana.ondemand.com".to_owned()],
            bound_services: vec![
                "bookshop-hana".to_owned(),
                "bookshop-xsuaa".to_owned(),
                "bookshop-destination".to_owned(),
                "bookshop-credstore".to_owned(),
                "bookshop-event-mesh".to_owned(),
            ],
            env: BTreeMap::from([("NODE_ENV".to_owned(), "production".to_owned())]),
            logs: vec![
                "2027-01-01T00:00:01Z [APP/PROC/WEB/0] OUT [cds] - serving CatalogService { path: '/odata/v4/catalog' }".to_owned(),
                "2027-01-01T00:00:02Z [APP/PROC/WEB/0] OUT [cds] - server listening on port 8080".to_owned(),
            ],
        },
        CfApp {
            name: "bookshop-approuter".to_owned(),
            state: "STARTED".to_owned(),
            instances: 1,
            memory_mb: 256,
            disk_mb: 512,
            buildpack: "nodejs_buildpack".to_owned(),
            routes: vec!["dev-sandbox-approuter.cfapps.eu10.hana.ondemand.com".to_owned()],
            bound_services: vec![
                "bookshop-xsuaa".to_owned(),
                "bookshop-destination".to_owned(),
            ],
            env: BTreeMap::new(),
            logs: vec![
                "2027-01-01T00:00:01Z [APP/PROC/WEB/0] OUT Application Router listening on port 8080".to_owned(),
            ],
        },
    ];

    let routes = vec![
        CfRoute {
            host: "dev-sandbox-bookshop-srv".to_owned(),
            domain: "cfapps.eu10.hana.ondemand.com".to_owned(),
            path: None,
            apps: vec!["bookshop-srv".to_owned()],
        },
        CfRoute {
            host: "dev-sandbox-approuter".to_owned(),
            domain: "cfapps.eu10.hana.ondemand.com".to_owned(),
            path: None,
            apps: vec!["bookshop-approuter".to_owned()],
        },
    ];

    let cf_org = CfOrg {
        id: "org-sap-dev".to_owned(),
        name: "sap-dev-org".to_owned(),
        api_endpoint: "https://api.cf.eu10.hana.ondemand.com".to_owned(),
        spaces: vec![CfSpace {
            id: "space-dev".to_owned(),
            name: "dev".to_owned(),
            apps,
            service_instances,
            service_bindings,
            service_keys: Vec::new(),
            routes,
        }],
    };

    let kyma_namespaces = vec![KymaNamespace {
        name: "default".to_owned(),
        deployments: vec![KymaDeployment {
            name: "ai-orchestrator".to_owned(),
            image: "ghcr.io/sap-samples/ai-orchestrator:sandbox".to_owned(),
            replicas: 1,
            ready_replicas: 1,
            status: "Running".to_owned(),
            logs: vec![
                "2027-01-01T00:00:03Z [ai-orchestrator] INFO Starting AI Orchestrator on Kyma runtime on SAP platform".to_owned(),
                "2027-01-01T00:00:04Z [ai-orchestrator] INFO Bound OAuth 2.0 service on SAP platform secret 'ai-xsuaa-secret'".to_owned(),
                "2027-01-01T00:00:05Z [ai-orchestrator] INFO Ready to serve requests on :8080".to_owned(),
            ],
        }],
        services: vec![KymaService {
            name: "ai-orchestrator".to_owned(),
            service_type: "ClusterIP".to_owned(),
            cluster_ip: "10.96.10.42".to_owned(),
            port: 8080,
            target_port: 8080,
            selector: BTreeMap::from([("app".to_owned(), "ai-orchestrator".to_owned())]),
        }],
        api_rules: vec![KymaApiRule {
            name: "ai-orchestrator-api".to_owned(),
            host: "ai-orchestrator.sandbox.kyma.ondemand.com".to_owned(),
            service_name: "ai-orchestrator".to_owned(),
            service_port: 8080,
            gateway: "kyma-system/kyma-gateway".to_owned(),
            methods: vec!["GET".to_owned(), "POST".to_owned()],
            access_strategy: "jwt".to_owned(),
            status: "OK".to_owned(),
        }],
        service_bindings: vec![KymaServiceBinding {
            name: "ai-xsuaa-binding".to_owned(),
            service_instance: "bookshop-xsuaa".to_owned(),
            secret_name: "ai-xsuaa-secret".to_owned(),
        }],
    }];

    let destinations = vec![
        DestinationEntry {
            name: "srv-api".to_owned(),
            url: "https://dev-sandbox-srv.cfapps.eu10.hana.ondemand.com".to_owned(),
            destination_type: "HTTP".to_owned(),
            proxy_type: "Internet".to_owned(),
            authentication: "OAuth2UserTokenExchange".to_owned(),
            description: Some(
                "CAP backend OData V4 service destination (srv-api) on Cloud Foundry runtime on SAP platform"
                    .to_owned(),
            ),
            cloud_connector_location_id: None,
            properties: BTreeMap::from([(
                "forwardAuthToken".to_owned(),
                "true".to_owned(),
            )]),
        },
        DestinationEntry {
            name: "cap-bookshop".to_owned(),
            url: "https://dev-sandbox-bookshop-srv.cfapps.eu10.hana.ondemand.com".to_owned(),
            destination_type: "HTTP".to_owned(),
            proxy_type: "Internet".to_owned(),
            authentication: "OAuth2UserTokenExchange".to_owned(),
            description: Some(
                "CAP Bookshop OData V4 service on Cloud Foundry runtime on SAP platform".to_owned(),
            ),
            cloud_connector_location_id: None,
            properties: BTreeMap::from([(
                "HTML5.DynamicDestination".to_owned(),
                "true".to_owned(),
            )]),
        },
        DestinationEntry {
            name: "abap-flight-rap".to_owned(),
            url: "https://abap-flight.cfapps.eu10.hana.ondemand.com".to_owned(),
            destination_type: "HTTP".to_owned(),
            proxy_type: "Internet".to_owned(),
            authentication: "OAuth2ClientCredentials".to_owned(),
            description: Some("ABAP Cloud Flight RAP OData V4 service".to_owned()),
            cloud_connector_location_id: None,
            properties: BTreeMap::new(),
        },
        DestinationEntry {
            name: "python-ai-svc".to_owned(),
            url: "https://python-ai-svc.cfapps.eu10.hana.ondemand.com".to_owned(),
            destination_type: "HTTP".to_owned(),
            proxy_type: "Internet".to_owned(),
            authentication: "OAuth2ClientCredentials".to_owned(),
            description: Some(
                "Python AI & vector search microservice on SAP Business AI Platform".to_owned(),
            ),
            cloud_connector_location_id: None,
            properties: BTreeMap::new(),
        },
        DestinationEntry {
            name: "s4-onprem-cloud-connector".to_owned(),
            url: "http://s4hana.virtual:44300".to_owned(),
            destination_type: "HTTP".to_owned(),
            proxy_type: "OnPremise".to_owned(),
            authentication: "PrincipalPropagation".to_owned(),
            description: Some(
                "SAP S/4HANA on-premise system exposed via Cloud Connector".to_owned(),
            ),
            cloud_connector_location_id: Some("EU_HQ".to_owned()),
            properties: BTreeMap::from([("sap-client".to_owned(), "100".to_owned())]),
        },
    ];

    let cloud_connector_mappings = vec![CloudConnectorMapping {
        virtual_host: "s4hana.virtual".to_owned(),
        virtual_port: 44300,
        internal_host: "s4prod.corp.internal".to_owned(),
        internal_port: 44300,
        protocol: "HTTPS".to_owned(),
        location_id: Some("EU_HQ".to_owned()),
        description: "Primary SAP S/4HANA on-premise OData gateway tunnel".to_owned(),
        accessible_resources: vec!["/sap/opu/odata4/".to_owned(), "/sap/opu/odata/".to_owned()],
    }];

    let event_mesh_topics = vec![
        EventMeshTopic {
            topic: "sap/bookshop/order/created/v1".to_owned(),
            namespace: "sap/bookshop/v1".to_owned(),
            subscribers: vec!["python-ai-svc".to_owned()],
            published_count: 3,
            last_event: Some("Order #1003 created (42.00 EUR)".to_owned()),
        },
        EventMeshTopic {
            topic: "sap/flight/booking/updated/v1".to_owned(),
            namespace: "sap/flight/v1".to_owned(),
            subscribers: vec!["bookshop-srv".to_owned()],
            published_count: 1,
            last_event: Some("Booking #2001 confirmed".to_owned()),
        },
    ];

    let credstore_entries = vec![
        CredStoreEntry {
            namespace: "sandbox-ai".to_owned(),
            name: "embedding-api-key".to_owned(),
            kind: "password".to_owned(),
            value_preview: "simulated-sandbox-cred-embed-****".to_owned(),
        },
        CredStoreEntry {
            namespace: "sandbox-s4".to_owned(),
            name: "technical-comm-user".to_owned(),
            kind: "key".to_owned(),
            value_preview: "simulated-sandbox-cred-comm-****".to_owned(),
        },
    ];

    let audit_log = vec![AuditLogEntry {
        seq: 1,
        timestamp: "2027-01-01T00:00:00Z".to_owned(),
        actor: "system".to_owned(),
        action: "topology.seed".to_owned(),
        target: "dev-sandbox".to_owned(),
        outcome: "SUCCESS".to_owned(),
        detail: "Seeded SAP Business AI Platform educational sandbox topology".to_owned(),
    }];

    PlatformTopology {
        global_account: GlobalAccount {
            id: "sap-dev-global".to_owned(),
            name: "sap-dev-global".to_owned(),
            display_name: "SAP Business AI Platform Developer Global Account".to_owned(),
            commercial_model: "Pay-As-You-Go Sandbox".to_owned(),
            region_host: "eu10.hana.ondemand.com".to_owned(),
        },
        directories: vec![Directory {
            id: "dir-engineering".to_owned(),
            name: "Engineering Sandbox".to_owned(),
            parent_id: Some("sap-dev-global".to_owned()),
            subaccount_ids: vec!["dev-sandbox".to_owned()],
        }],
        subaccounts: vec![Subaccount {
            id: "dev-sandbox".to_owned(),
            name: "dev-sandbox".to_owned(),
            display_name: "Developer Sandbox (EU10)".to_owned(),
            region: "eu10".to_owned(),
            subdomain: "dev-sandbox-eu10".to_owned(),
            directory_id: Some("dir-engineering".to_owned()),
            entitlements,
            cf_org: Some(cf_org),
            kyma_namespaces,
            role_collections: vec![
                RoleCollectionRecord {
                    name: "Subaccount Administrator".to_owned(),
                    description: "Administrative access to SAP Business AI Platform subaccount"
                        .to_owned(),
                    is_read_only: true,
                    roles: vec![
                        "Subaccount Administrator".to_owned(),
                        "Destination Administrator".to_owned(),
                    ],
                    users: vec![
                        "developer@sap.example".to_owned(),
                        "admin@sap.example".to_owned(),
                    ],
                },
                RoleCollectionRecord {
                    name: "Subaccount Viewer".to_owned(),
                    description: "Read-only access to SAP Business AI Platform subaccount"
                        .to_owned(),
                    is_read_only: true,
                    roles: vec!["Subaccount Viewer".to_owned()],
                    users: vec!["viewer@sap.example".to_owned()],
                },
                RoleCollectionRecord {
                    name: "Business_Application_Studio_Developer".to_owned(),
                    description: "Developer access to SAP Business Application Studio".to_owned(),
                    is_read_only: false,
                    roles: vec!["Business_Application_Studio_Developer".to_owned()],
                    users: vec!["developer@sap.example".to_owned()],
                },
                RoleCollectionRecord {
                    name: "BookshopAdministrator".to_owned(),
                    description: "Administrator role collection for Bookshop CAP service"
                        .to_owned(),
                    is_read_only: false,
                    roles: vec!["Bookshop Admin".to_owned()],
                    users: vec!["admin@sap.example".to_owned()],
                },
            ],
        }],
        destinations,
        cloud_connector_mappings,
        event_mesh_topics,
        credstore_entries,
        audit_log,
        target: CliTargetState {
            logged_in_btp: true,
            logged_in_cf: true,
            user: "developer@sap.example".to_owned(),
            global_account_id: "sap-dev-global".to_owned(),
            subaccount_id: "dev-sandbox".to_owned(),
            cf_org: "sap-dev-org".to_owned(),
            cf_space: "dev".to_owned(),
        },
    }
}

impl PlatformTopology {
    pub fn active_subaccount(&self) -> Option<&Subaccount> {
        self.subaccounts
            .iter()
            .find(|s| s.id == self.target.subaccount_id || s.name == self.target.subaccount_id)
            .or_else(|| self.subaccounts.first())
    }

    pub fn active_subaccount_mut(&mut self) -> Option<&mut Subaccount> {
        let target_id = self.target.subaccount_id.clone();
        if let Some(idx) = self
            .subaccounts
            .iter()
            .position(|s| s.id == target_id || s.name == target_id)
        {
            self.subaccounts.get_mut(idx)
        } else {
            self.subaccounts.first_mut()
        }
    }

    pub fn active_space(&self) -> Option<&CfSpace> {
        let space_name = &self.target.cf_space;
        let sub = self.active_subaccount()?;
        let org = sub.cf_org.as_ref()?;
        org.spaces
            .iter()
            .find(|sp| sp.name == *space_name)
            .or_else(|| org.spaces.first())
    }

    pub fn active_space_mut(&mut self) -> Option<&mut CfSpace> {
        let space_name = self.target.cf_space.clone();
        let sub = self.active_subaccount_mut()?;
        let org = sub.cf_org.as_mut()?;
        if let Some(idx) = org.spaces.iter().position(|sp| sp.name == space_name) {
            org.spaces.get_mut(idx)
        } else {
            org.spaces.first_mut()
        }
    }

    pub fn record_audit(
        &mut self,
        actor: impl Into<String>,
        action: impl Into<String>,
        target: impl Into<String>,
        outcome: impl Into<String>,
        detail: impl Into<String>,
    ) {
        let seq = self.audit_log.len() + 1;
        let mins = (seq / 60) % 60;
        let secs = seq % 60;
        self.audit_log.push(AuditLogEntry {
            seq,
            timestamp: format!("2027-01-01T00:{mins:02}:{secs:02}Z"),
            actor: actor.into(),
            action: action.into(),
            target: target.into(),
            outcome: outcome.into(),
            detail: detail.into(),
        });
    }

    pub fn publish_event(&mut self, topic_name: &str, namespace: &str, summary: impl Into<String>) {
        let summary = summary.into();
        if let Some(existing) = self
            .event_mesh_topics
            .iter_mut()
            .find(|t| t.topic == topic_name)
        {
            existing.published_count = existing.published_count.saturating_add(1);
            existing.last_event = Some(summary);
        } else {
            self.event_mesh_topics.push(EventMeshTopic {
                topic: topic_name.to_owned(),
                namespace: namespace.to_owned(),
                subscribers: Vec::new(),
                published_count: 1,
                last_event: Some(summary),
            });
        }
    }

    /// Generates realistic `VCAP_SERVICES` JSON with clearly marked synthetic sandbox credentials.
    pub fn generate_vcap_services(&self, app_name: Option<&str>) -> serde_json::Value {
        let Some(sub) = self.active_subaccount() else {
            return serde_json::json!({});
        };
        let Some(space) = self.active_space() else {
            return serde_json::json!({});
        };

        let bound_set: Option<Vec<String>> = app_name.map(|name| {
            let mut names: Vec<String> = space
                .service_bindings
                .iter()
                .filter(|b| b.app_name == name)
                .map(|b| b.service_instance.clone())
                .collect();
            if let Some(app) = space.apps.iter().find(|a| a.name == name) {
                for svc in &app.bound_services {
                    if !names.contains(svc) {
                        names.push(svc.clone());
                    }
                }
            }
            names
        });

        let mut grouped: BTreeMap<String, Vec<serde_json::Value>> = BTreeMap::new();
        for inst in &space.service_instances {
            if let Some(ref allowed) = bound_set
                && !allowed.iter().any(|s| s == &inst.name)
            {
                continue;
            }
            let entry = serde_json::json!({
                "name": inst.name,
                "instance_name": inst.name,
                "binding_name": app_name.map(|a| format!("{a}-{}", inst.name)),
                "label": inst.service,
                "display_name": inst.display_name,
                "plan": inst.plan,
                "tags": inst.tags,
                "credentials": synthetic_credentials(inst, &sub.subdomain, &sub.region),
            });
            grouped.entry(inst.service.clone()).or_default().push(entry);
        }

        serde_json::to_value(grouped).unwrap_or_else(|_| serde_json::json!({}))
    }

    /// Generates realistic `VCAP_APPLICATION` JSON for the Cloud Foundry runtime on SAP platform.
    pub fn generate_vcap_application(&self, app_name: Option<&str>) -> serde_json::Value {
        let sub = self.active_subaccount();
        let space = self.active_space();
        let app = app_name
            .and_then(|n| space.and_then(|sp| sp.apps.iter().find(|a| a.name == n)))
            .or_else(|| space.and_then(|sp| sp.apps.first()));

        let resolved_name = app_name
            .map(str::to_owned)
            .or_else(|| app.map(|a| a.name.clone()))
            .unwrap_or_else(|| "sandbox-app".to_owned());
        let region = sub.map(|s| s.region.as_str()).unwrap_or("eu10");
        let subdomain = sub
            .map(|s| s.subdomain.as_str())
            .unwrap_or("dev-sandbox-eu10");
        let uris = app
            .map(|a| a.routes.clone())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| {
                vec![format!(
                    "{subdomain}-{resolved_name}.cfapps.{region}.hana.ondemand.com"
                )]
            });

        serde_json::json!({
            "application_id": format!("simulated-sandbox-app-{}", resolved_name),
            "application_name": resolved_name,
            "application_uris": uris,
            "uris": uris,
            "cf_api": sub.and_then(|s| s.cf_org.as_ref()).map(|o| o.api_endpoint.as_str()).unwrap_or("https://api.cf.eu10.hana.ondemand.com"),
            "organization_name": self.target.cf_org,
            "space_name": self.target.cf_space,
            "space_id": space.map(|s| s.id.as_str()).unwrap_or("space-dev"),
            "limits": {
                "mem": app.map(|a| a.memory_mb).unwrap_or(512),
                "disk": app.map(|a| a.disk_mb).unwrap_or(1024),
                "fds": 16384
            },
            "platform": "Cloud Foundry runtime on SAP platform (simulated sandbox)"
        })
    }
    /// Generates realistic service key JSON for a Cloud Foundry service instance.
    pub fn generate_service_key_credentials(&self, instance_name: &str) -> serde_json::Value {
        let region = self
            .active_subaccount()
            .map(|s| s.region.as_str())
            .unwrap_or("eu10");
        let subdomain = self
            .active_subaccount()
            .map(|s| s.subdomain.as_str())
            .unwrap_or("dev-sandbox-eu10");
        if let Some(inst) = self.active_space().and_then(|sp| {
            sp.service_instances
                .iter()
                .find(|s| s.name == instance_name)
        }) {
            return synthetic_credentials(inst, subdomain, region);
        }
        // Fallback: realistic CIS / UAA sandbox credentials
        cis_service_key_credentials(region, subdomain)
    }
}

pub fn cis_service_key_credentials(region: &str, subdomain: &str) -> serde_json::Value {
    serde_json::json!({
        "endpoints": {
            "accounts_service_url": format!("https://accounts-service.cfapps.{region}.hana.ondemand.com"),
            "entitlements_service_url": format!("https://entitlements-service.cfapps.{region}.hana.ondemand.com"),
            "provisioning_service_url": format!("https://provisioning-service.cfapps.{region}.hana.ondemand.com")
        },
        "grant_type": "client_credentials",
        "sap.cloud.service": "com.sap.cis",
        "uaa": {
            "url": format!("https://sandbox.authentication.{region}.hana.ondemand.com"),
            "clientid": "sb-cis-sandbox",
            "clientsecret": "simulated-sandbox-secret",
            "uaadomain": format!("authentication.{region}.hana.ondemand.com"),
            "identityzone": subdomain
        }
    })
}

fn synthetic_credentials(
    inst: &CfServiceInstance,
    subdomain: &str,
    region: &str,
) -> serde_json::Value {
    let id = &inst.name;
    match inst.service.to_ascii_lowercase().as_str() {
        "cis" | "cis-local" | "cloud-management" => cis_service_key_credentials(region, subdomain),
        "xsuaa" | "uaa" => {
            let xsappname = inst
                .parameters
                .get("xsappname")
                .and_then(|v| v.as_str())
                .unwrap_or(id);
            serde_json::json!({
                "xsappname": xsappname,
                "tenantmode": inst.parameters.get("tenant-mode").and_then(|v| v.as_str()).unwrap_or("dedicated"),
                "clientid": format!("simulated-sandbox-client-{id}"),
                "clientsecret": format!("simulated-sandbox-secret-{id}"),
                "url": format!("https://{subdomain}.authentication.{region}.hana.ondemand.com"),
                "uaadomain": format!("authentication.{region}.hana.ondemand.com"),
                "verificationkey": "simulated-sandbox-public-key-do-not-use-in-prod",
                "identityzone": subdomain,
                "serviceDisplayName": "OAuth 2.0 service on SAP platform"
            })
        }
        "hana-cloud" => {
            let host = format!("simulated-sandbox-{id}.{region}.hanacloud.ondemand.com");
            let db_id = deterministic_uuid(&format!("hana-cloud:{id}:{region}"));
            let memory_gb = inst
                .parameters
                .pointer("/data/memory")
                .and_then(|v| v.as_u64())
                .unwrap_or(32);
            serde_json::json!({
                "host": host,
                "port": "443",
                "sqlEndpoint": format!("{host}:443"),
                "database_id": db_id,
                "user": format!("simulated-sandbox-dbadmin-{id}"),
                "password": format!("simulated-sandbox-hana-pass-{id}"),
                "certificate": "-----BEGIN CERTIFICATE-----\nSIMULATED-SANDBOX-HANA-CLOUD\n-----END CERTIFICATE-----",
                "driver": "com.sap.db.jdbc.Driver",
                "url": format!("jdbc:sap://{host}:443?encrypt=true"),
                "encrypt": true,
                "memoryGB": memory_gb,
                "status": inst.status,
                "serviceDisplayName": "SAP HANA Cloud"
            })
        }
        "hana" => {
            let host = format!("simulated-sandbox-hana.{region}.hanacloud.ondemand.com");
            let schema = format!("SIM_{}", id.to_ascii_uppercase().replace('-', "_"));
            serde_json::json!({
                "host": host,
                "port": "443",
                "schema": schema,
                "user": format!("simulated-sandbox-hdi-user-{id}"),
                "password": format!("simulated-sandbox-hdi-pass-{id}"),
                "hdi_user": format!("simulated-sandbox-hdi-dt-{id}"),
                "hdi_password": format!("simulated-sandbox-hdi-dt-pass-{id}"),
                "certificate": "-----BEGIN CERTIFICATE-----\nSIMULATED-SANDBOX-HDI\n-----END CERTIFICATE-----",
                "driver": "com.sap.db.jdbc.Driver",
                "url": format!("jdbc:sap://{host}:443?encrypt=true&currentschema={schema}"),
                "encrypt": true,
                "serviceDisplayName": "SAP HANA Cloud"
            })
        }
        "postgresql-db" | "postgresql" => serde_json::json!({
            "hostname": format!("simulated-sandbox-pg.{region}.postgres.ondemand.com"),
            "port": 5432,
            "dbname": format!("sim_{}", id.replace('-', "_")),
            "username": format!("simulated-sandbox-pg-user-{id}"),
            "password": format!("simulated-sandbox-pg-pass-{id}"),
            "uri": format!("postgres://simulated-sandbox-pg-user-{id}:simulated-sandbox-pg-pass-{id}@simulated-sandbox-pg.{region}.postgres.ondemand.com:5432/sim_{}", id.replace('-', "_")),
            "serviceDisplayName": "PostgreSQL service on SAP platform"
        }),
        "destination" => serde_json::json!({
            "uri": format!("https://destination-configuration.cfapps.{region}.hana.ondemand.com"),
            "clientid": format!("simulated-sandbox-dest-client-{id}"),
            "clientsecret": format!("simulated-sandbox-dest-secret-{id}"),
            "url": format!("https://{subdomain}.authentication.{region}.hana.ondemand.com")
        }),
        "credstore" => serde_json::json!({
            "url": format!("https://credstore.cfapps.{region}.hana.ondemand.com"),
            "username": format!("simulated-sandbox-cred-user-{id}"),
            "password": format!("simulated-sandbox-cred-pass-{id}"),
            "encryption": {
                "client_private_key": "simulated-sandbox-rsa-private-key",
                "server_public_key": "simulated-sandbox-rsa-public-key"
            }
        }),
        "event-mesh" | "enterprise-messaging" => serde_json::json!({
            "namespace": inst.parameters.get("namespace").and_then(|v| v.as_str()).unwrap_or("sap/sandbox/v1"),
            "messaging": [{
                "protocol": ["httprest"],
                "uri": format!("https://enterprise-messaging-pubsub.cfapps.{region}.hana.ondemand.com"),
                "oa2": {
                    "clientid": format!("simulated-sandbox-em-client-{id}"),
                    "clientsecret": format!("simulated-sandbox-em-secret-{id}"),
                    "tokenendpoint": format!("https://{subdomain}.authentication.{region}.hana.ondemand.com/oauth/token")
                }
            }]
        }),
        "objectstore" | "object-store" => serde_json::json!({
            "bucket": format!("simulated-sandbox-bucket-{id}"),
            "region": region,
            "access_key_id": format!("simulated-sandbox-ak-{id}"),
            "secret_access_key": format!("simulated-sandbox-sk-{id}"),
            "serviceDisplayName": "Object Store service on SAP platform"
        }),
        "application-logs" | "alert-notification" => serde_json::json!({
            "url": format!("https://{}.cfapps.{region}.hana.ondemand.com", inst.service),
            "clientid": format!("simulated-sandbox-client-{id}"),
            "clientsecret": format!("simulated-sandbox-secret-{id}"),
            "serviceDisplayName": inst.display_name
        }),
        _ => serde_json::json!({
            "uri": format!("https://{id}.cfapps.{region}.hana.ondemand.com"),
            "clientid": format!("simulated-sandbox-client-{id}"),
            "clientsecret": format!("simulated-sandbox-secret-{id}")
        }),
    }
}
