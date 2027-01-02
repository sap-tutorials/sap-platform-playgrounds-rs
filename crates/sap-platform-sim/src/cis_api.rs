//! **SAP Cloud Management service on SAP platform** (CIS) Core Services REST API
//! simulator and `curl` CLI emulator (pure Rust, zero network/OS deps, WASM-ready).

use crate::security::mint_simulated_jwt;
use crate::topology::{
    CfOrg, CfSpace, Directory, PlatformTopology, Subaccount, deterministic_uuid,
    service_display_name,
};
use sap_playground_core::WorkspaceFile;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CisHttpResponse {
    pub status: u16,
    pub reason: String,
    pub headers: BTreeMap<String, String>,
    pub body: Value,
}

impl CisHttpResponse {
    fn json(status: u16, reason: &str, body: Value) -> Self {
        let mut headers = BTreeMap::new();
        headers.insert(
            "content-type".to_owned(),
            "application/json; charset=utf-8".to_owned(),
        );
        headers.insert(
            "x-sap-service".to_owned(),
            "SAP Cloud Management service on SAP platform".to_owned(),
        );
        Self {
            status,
            reason: reason.to_owned(),
            headers,
            body,
        }
    }
}

/// Serializes a `Directory` into the standard CIS Accounts Service v1 JSON shape.
pub fn directory_to_cis_json(dir: &Directory, global_account_guid: &str, actor: &str) -> Value {
    json!({
        "guid": dir.guid(),
        "id": dir.id,
        "displayName": dir.name,
        "globalAccountGUID": global_account_guid,
        "parentGUID": dir.parent_id.as_deref().unwrap_or(global_account_guid),
        "directoryType": "FOLDER",
        "directoryFeatures": ["DEFAULT"],
        "entityState": "OK",
        "state": "OK",
        "stateMessage": "Directory created.",
        "subaccountsCount": dir.subaccount_ids.len(),
        "subaccountIds": dir.subaccount_ids,
        "createdBy": actor,
        "createdDate": "2027-01-01T00:00:00Z",
        "modifiedDate": "2027-01-01T00:00:00Z",
        "platform": "SAP Business AI Platform"
    })
}

/// Serializes a `Subaccount` into the standard CIS Accounts Service v1 JSON shape.
pub fn subaccount_to_cis_json(sub: &Subaccount, global_account_guid: &str, actor: &str) -> Value {
    json!({
        "guid": sub.guid(),
        "id": sub.id,
        "technicalName": sub.name,
        "displayName": sub.display_name,
        "globalAccountGUID": global_account_guid,
        "parentGUID": sub.directory_id.as_deref().unwrap_or(global_account_guid),
        "region": sub.region,
        "subdomain": sub.subdomain,
        "betaEnabled": false,
        "usedForProduction": "NOT_USED_FOR_PRODUCTION",
        "state": "OK",
        "stateMessage": "Subaccount created.",
        "createdBy": actor,
        "createdDate": "2027-01-01T00:00:00Z",
        "modifiedDate": "2027-01-01T00:00:00Z",
        "platform": "SAP Business AI Platform"
    })
}

fn extract_path(raw_url: &str) -> String {
    let without_query = raw_url.split('?').next().unwrap_or(raw_url);
    if let Some(rest) = without_query
        .strip_prefix("https://")
        .or_else(|| without_query.strip_prefix("http://"))
    {
        if let Some(slash_idx) = rest.find('/') {
            rest[slash_idx..].to_owned()
        } else {
            "/".to_owned()
        }
    } else if without_query.starts_with('/') {
        without_query.to_owned()
    } else {
        format!("/{without_query}")
    }
}

fn normalize_path(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Dispatches a simulated HTTP request against **SAP Cloud Management service on SAP platform**
/// Core Services REST APIs (`/accounts/v1/...`, `/entitlements/v1/...`, `/provisioning/v1/...`, `/oauth/token`).
pub fn handle_cis_request(
    method: &str,
    url: &str,
    body: Option<&str>,
    topology: &mut PlatformTopology,
) -> CisHttpResponse {
    let method_upper = method.trim().to_ascii_uppercase();
    let path = normalize_path(&extract_path(url));
    let actor = topology.target.user.clone();
    let ga_guid = topology.global_account.id.clone();

    // OAuth 2.0 token minting endpoint (OAuth 2.0 service on SAP platform)
    if path == "/oauth/token" || path.ends_with("/oauth/token") {
        if method_upper != "GET" && method_upper != "POST" {
            return CisHttpResponse::json(
                405,
                "Method Not Allowed",
                json!({
                    "error": "method_not_allowed",
                    "error_description": format!("HTTP {method_upper} is not allowed on /oauth/token.")
                }),
            );
        }
        let scopes = vec![
            "cis-central!b13.subaccount.read".to_owned(),
            "cis-central!b13.subaccount.write".to_owned(),
            "cis-central!b13.entitlements.read".to_owned(),
            "cis-central!b13.provisioning.read".to_owned(),
        ];
        let jwt = mint_simulated_jwt(None, "admin", Some(&actor), &[], &scopes);
        topology.record_audit(
            actor,
            "cis.oauth.token",
            "/oauth/token",
            "SUCCESS",
            "Minted simulated CIS Bearer token via OAuth 2.0 service on SAP platform",
        );
        return CisHttpResponse::json(
            200,
            "OK",
            json!({
                "access_token": jwt.token,
                "token_type": "bearer",
                "expires_in": 43199,
                "scope": scopes.join(" "),
                "jti": deterministic_uuid(&format!("cis-token:{}", topology.audit_log.len())),
                "service": "OAuth 2.0 service on SAP platform"
            }),
        );
    }

    // Accounts Service v1
    if path == "/accounts/v1/globalAccount" {
        if method_upper != "GET" {
            return method_not_allowed(&method_upper, &path);
        }
        let ga = &topology.global_account;
        return CisHttpResponse::json(
            200,
            "OK",
            json!({
                "guid": ga.id,
                "displayName": ga.display_name,
                "subdomain": ga.name,
                "commercialModel": ga.commercial_model,
                "regionHost": ga.region_host,
                "entityState": "OK",
                "stateMessage": "Global account active on SAP Business AI Platform.",
                "subaccountsCount": topology.subaccounts.len(),
                "directoriesCount": topology.directories.len()
            }),
        );
    }

    if path == "/accounts/v1/subaccounts" {
        match method_upper.as_str() {
            "GET" => {
                let items: Vec<Value> = topology
                    .subaccounts
                    .iter()
                    .map(|s| subaccount_to_cis_json(s, &ga_guid, &actor))
                    .collect();
                return CisHttpResponse::json(200, "OK", json!({ "value": items }));
            }
            "POST" => {
                let raw_body = body.unwrap_or("{}");
                let payload: Value = match serde_json::from_str(raw_body) {
                    Ok(v) => v,
                    Err(err) => {
                        return CisHttpResponse::json(
                            400,
                            "Bad Request",
                            json!({
                                "error": {
                                    "code": 400,
                                    "message": format!("Invalid JSON request body for POST /accounts/v1/subaccounts: {err}")
                                }
                            }),
                        );
                    }
                };

                let display_name = payload
                    .get("displayName")
                    .or_else(|| payload.get("display_name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("API Sandbox Subaccount")
                    .to_owned();
                let region = payload
                    .get("region")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("eu10")
                    .to_owned();
                let slug = slugify(&display_name);
                let subdomain = payload
                    .get("subdomain")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{slug}-{region}"));

                if topology
                    .subaccounts
                    .iter()
                    .any(|s| s.subdomain == subdomain)
                {
                    return CisHttpResponse::json(
                        409,
                        "Conflict",
                        json!({
                            "error": {
                                "code": 409,
                                "message": format!("Subaccount with subdomain '{subdomain}' already exists.")
                            }
                        }),
                    );
                }

                let guid = deterministic_uuid(&format!(
                    "cis-subaccount:{}:{}:{}",
                    subdomain,
                    region,
                    topology.subaccounts.len()
                ));

                let cf_org = CfOrg {
                    id: format!("org-{slug}"),
                    name: format!("{slug}-org"),
                    api_endpoint: format!("https://api.cf.{region}.hana.ondemand.com"),
                    spaces: vec![CfSpace {
                        id: format!("space-{slug}-dev"),
                        name: "dev".to_owned(),
                        apps: Vec::new(),
                        service_instances: Vec::new(),
                        service_bindings: Vec::new(),
                        service_keys: Vec::new(),
                        routes: Vec::new(),
                    }],
                };

                let created = Subaccount {
                    id: guid.clone(),
                    name: slug,
                    display_name: display_name.clone(),
                    region: region.clone(),
                    subdomain: subdomain.clone(),
                    directory_id: topology.directories.first().map(|d| d.id.clone()),
                    entitlements: Vec::new(),
                    cf_org: Some(cf_org),
                    kyma_namespaces: Vec::new(),
                    role_collections: Vec::new(),
                };
                let response_json = subaccount_to_cis_json(&created, &ga_guid, &actor);
                topology.subaccounts.push(created);
                if let Some(dir) = topology.directories.first_mut() {
                    dir.subaccount_ids.push(guid.clone());
                }
                topology.record_audit(
                    actor,
                    "cis.subaccount.create",
                    guid,
                    "SUCCESS",
                    format!(
                        "Created subaccount '{display_name}' ({region}/{subdomain}) via SAP Cloud Management service on SAP platform"
                    ),
                );
                return CisHttpResponse::json(201, "Created", response_json);
            }
            _ => return method_not_allowed(&method_upper, &path),
        }
    }

    if let Some(target_guid) = path.strip_prefix("/accounts/v1/subaccounts/") {
        let target_guid = target_guid.trim();
        if target_guid.contains('/') || target_guid.is_empty() {
            return not_found(&path);
        }
        match method_upper.as_str() {
            "GET" => {
                if let Some(sub) = topology.subaccounts.iter().find(|s| {
                    s.id == target_guid
                        || s.name == target_guid
                        || s.subdomain == target_guid
                        || s.guid() == target_guid
                }) {
                    return CisHttpResponse::json(
                        200,
                        "OK",
                        subaccount_to_cis_json(sub, &ga_guid, &actor),
                    );
                }
                return CisHttpResponse::json(
                    404,
                    "Not Found",
                    json!({
                        "error": {
                            "code": 404,
                            "message": format!("Subaccount '{target_guid}' not found.")
                        }
                    }),
                );
            }
            "DELETE" => {
                let idx = topology.subaccounts.iter().position(|s| {
                    s.id == target_guid
                        || s.name == target_guid
                        || s.subdomain == target_guid
                        || s.guid() == target_guid
                });
                let Some(pos) = idx else {
                    return CisHttpResponse::json(
                        404,
                        "Not Found",
                        json!({
                            "error": {
                                "code": 404,
                                "message": format!("Subaccount '{target_guid}' not found.")
                            }
                        }),
                    );
                };
                let removed = topology.subaccounts.remove(pos);
                let removed_guid = removed.guid();
                let removed_id = removed.id.clone();
                for dir in &mut topology.directories {
                    dir.subaccount_ids
                        .retain(|id| id != &removed_id && id != &removed_guid);
                }
                if (topology.target.subaccount_id == removed_id
                    || topology.target.subaccount_id == removed_guid)
                    && let Some(first) = topology.subaccounts.first()
                {
                    topology.target.subaccount_id = first.id.clone();
                }
                let mut deleted_json = subaccount_to_cis_json(&removed, &ga_guid, &actor);
                if let Some(obj) = deleted_json.as_object_mut() {
                    obj.insert("state".to_owned(), Value::String("DELETED".to_owned()));
                    obj.insert(
                        "stateMessage".to_owned(),
                        Value::String("Subaccount deleted.".to_owned()),
                    );
                }
                topology.record_audit(
                    actor,
                    "cis.subaccount.delete",
                    removed_guid,
                    "SUCCESS",
                    format!(
                        "Deleted subaccount '{}' via SAP Cloud Management service on SAP platform",
                        removed.display_name
                    ),
                );
                return CisHttpResponse::json(200, "OK", deleted_json);
            }
            _ => return method_not_allowed(&method_upper, &path),
        }
    }

    // Directories Service v1
    if path == "/accounts/v1/directories" {
        match method_upper.as_str() {
            "GET" => {
                let items: Vec<Value> = topology
                    .directories
                    .iter()
                    .map(|d| directory_to_cis_json(d, &ga_guid, &actor))
                    .collect();
                return CisHttpResponse::json(200, "OK", json!({ "value": items }));
            }
            "POST" => {
                let raw_body = body.unwrap_or("{}");
                let payload: Value = match serde_json::from_str(raw_body) {
                    Ok(v) => v,
                    Err(err) => {
                        return CisHttpResponse::json(
                            400,
                            "Bad Request",
                            json!({
                                "error": {
                                    "code": 400,
                                    "message": format!("Invalid JSON request body for POST /accounts/v1/directories: {err}")
                                }
                            }),
                        );
                    }
                };
                let display_name = payload
                    .get("displayName")
                    .or_else(|| payload.get("display_name"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("API Sandbox Directory")
                    .to_owned();
                let parent_id = payload
                    .get("parentGUID")
                    .or_else(|| payload.get("parentId"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| Some(ga_guid.clone()));
                let slug = slugify(&display_name);
                let guid = deterministic_uuid(&format!(
                    "cis-directory:{}:{}",
                    slug,
                    topology.directories.len()
                ));
                let created = Directory {
                    id: guid.clone(),
                    name: display_name.clone(),
                    parent_id,
                    subaccount_ids: Vec::new(),
                };
                let response_json = directory_to_cis_json(&created, &ga_guid, &actor);
                topology.directories.push(created);
                topology.record_audit(
                    actor,
                    "cis.directory.create",
                    guid,
                    "SUCCESS",
                    format!(
                        "Created directory '{display_name}' via SAP Cloud Management service on SAP platform"
                    ),
                );
                return CisHttpResponse::json(201, "Created", response_json);
            }
            _ => return method_not_allowed(&method_upper, &path),
        }
    }

    if let Some(target_guid) = path.strip_prefix("/accounts/v1/directories/") {
        let target_guid = target_guid.trim();
        if target_guid.contains('/') || target_guid.is_empty() {
            return not_found(&path);
        }
        match method_upper.as_str() {
            "GET" => {
                if let Some(dir) = topology.directories.iter().find(|d| {
                    d.id == target_guid || d.name == target_guid || d.guid() == target_guid
                }) {
                    return CisHttpResponse::json(
                        200,
                        "OK",
                        directory_to_cis_json(dir, &ga_guid, &actor),
                    );
                }
                return CisHttpResponse::json(
                    404,
                    "Not Found",
                    json!({
                        "error": {
                            "code": 404,
                            "message": format!("Directory '{target_guid}' not found.")
                        }
                    }),
                );
            }
            "DELETE" => {
                let idx = topology.directories.iter().position(|d| {
                    d.id == target_guid || d.name == target_guid || d.guid() == target_guid
                });
                let Some(pos) = idx else {
                    return CisHttpResponse::json(
                        404,
                        "Not Found",
                        json!({
                            "error": {
                                "code": 404,
                                "message": format!("Directory '{target_guid}' not found.")
                            }
                        }),
                    );
                };
                let removed = topology.directories.remove(pos);
                let removed_guid = removed.guid();
                let removed_id = removed.id.clone();
                for sub in &mut topology.subaccounts {
                    if sub.directory_id.as_deref() == Some(removed_id.as_str())
                        || sub.directory_id.as_deref() == Some(removed_guid.as_str())
                    {
                        sub.directory_id = None;
                    }
                }
                let mut deleted_json = directory_to_cis_json(&removed, &ga_guid, &actor);
                if let Some(obj) = deleted_json.as_object_mut() {
                    obj.insert(
                        "entityState".to_owned(),
                        Value::String("DELETED".to_owned()),
                    );
                    obj.insert("state".to_owned(), Value::String("DELETED".to_owned()));
                    obj.insert(
                        "stateMessage".to_owned(),
                        Value::String("Directory deleted.".to_owned()),
                    );
                }
                topology.record_audit(
                    actor,
                    "cis.directory.delete",
                    removed_guid,
                    "SUCCESS",
                    format!(
                        "Deleted directory '{}' via SAP Cloud Management service on SAP platform",
                        removed.name
                    ),
                );
                return CisHttpResponse::json(200, "OK", deleted_json);
            }
            _ => return method_not_allowed(&method_upper, &path),
        }
    }

    // Entitlements Service v1
    if path == "/entitlements/v1/assignments" || path == "/entitlements/v1/globalAccountAssignments"
    {
        if method_upper != "GET" {
            return method_not_allowed(&method_upper, &path);
        }
        let mut by_service: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for sub in &topology.subaccounts {
            for ent in &sub.entitlements {
                by_service
                    .entry(ent.service_name.clone())
                    .or_default()
                    .push(json!({
                        "name": ent.plan,
                        "displayName": ent.plan,
                        "amount": ent.assigned,
                        "quota": ent.quota,
                        "used": ent.used,
                        "subaccountGUID": sub.guid(),
                        "subaccountName": sub.display_name
                    }));
            }
        }
        let entitled_services: Vec<Value> = by_service
            .into_iter()
            .map(|(svc, plans)| {
                json!({
                    "name": svc,
                    "displayName": service_display_name(&svc),
                    "servicePlans": plans
                })
            })
            .collect();
        return CisHttpResponse::json(
            200,
            "OK",
            json!({
                "globalAccountGUID": ga_guid,
                "entitledServices": entitled_services,
                "service": "SAP Cloud Management service on SAP platform"
            }),
        );
    }

    // Provisioning Service v1
    if path == "/provisioning/v1/environments" || path == "/provisioning/v1/availableEnvironments" {
        if method_upper != "GET" {
            return method_not_allowed(&method_upper, &path);
        }
        let mut env_instances = Vec::new();
        for sub in &topology.subaccounts {
            if let Some(ref org) = sub.cf_org {
                env_instances.push(json!({
                    "id": org.id,
                    "name": org.name,
                    "environmentType": "cloudfoundry",
                    "displayName": "Cloud Foundry runtime on SAP platform",
                    "landscapeLabel": format!("cf-{}", sub.region),
                    "dashboardUrl": org.api_endpoint,
                    "subaccountGUID": sub.guid(),
                    "state": "OK"
                }));
            }
            if !sub.kyma_namespaces.is_empty() {
                env_instances.push(json!({
                    "id": format!("kyma-{}", sub.id),
                    "name": format!("kyma-{}", sub.name),
                    "environmentType": "kyma",
                    "displayName": "Kyma runtime on SAP platform",
                    "landscapeLabel": format!("kyma-{}", sub.region),
                    "namespaces": sub.kyma_namespaces.len(),
                    "subaccountGUID": sub.guid(),
                    "state": "OK"
                }));
            }
        }
        return CisHttpResponse::json(
            200,
            "OK",
            json!({
                "environmentInstances": env_instances
            }),
        );
    }

    not_found(&path)
}

fn method_not_allowed(method: &str, path: &str) -> CisHttpResponse {
    CisHttpResponse::json(
        405,
        "Method Not Allowed",
        json!({
            "error": {
                "code": 405,
                "message": format!("HTTP {method} is not supported for '{path}'.")
            }
        }),
    )
}

fn not_found(path: &str) -> CisHttpResponse {
    CisHttpResponse::json(
        404,
        "Not Found",
        json!({
            "error": {
                "code": 404,
                "message": format!(
                    "Endpoint '{path}' not found in SAP Cloud Management service on SAP platform simulator. Supported paths: /accounts/v1/globalAccount, /accounts/v1/subaccounts, /accounts/v1/subaccounts/{{guid}}, /accounts/v1/directories, /accounts/v1/directories/{{guid}}, /entitlements/v1/assignments, /entitlements/v1/globalAccountAssignments, /provisioning/v1/environments, /oauth/token."
                )
            }
        }),
    )
}

fn slugify(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "subaccount".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Parses and executes a `curl` command line against the simulated
/// **SAP Cloud Management service on SAP platform** REST APIs.
/// Returns `(exit_code, output_lines, is_pure_json)`.
pub fn exec_curl_cli(
    args: &[String],
    files: &[WorkspaceFile],
    topology: &mut PlatformTopology,
) -> (i32, Vec<String>, bool) {
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help") {
        return (
            0,
            vec![
                "curl (SAP Cloud Management service on SAP platform REST API emulator)".to_owned(),
                "Usage: curl [-s] [-i] [-X METHOD] [-H 'Header: Value'] [-d '{...}'] <URL>".to_owned(),
                "Supported endpoints:".to_owned(),
                "  GET    https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/globalAccount".to_owned(),
                "  GET    https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/subaccounts".to_owned(),
                "  GET    https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/subaccounts/{guid}".to_owned(),
                "  POST   https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/subaccounts".to_owned(),
                "  DELETE https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/subaccounts/{guid}".to_owned(),
                "  GET    https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/directories".to_owned(),
                "  POST   https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/directories".to_owned(),
                "  GET    https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/directories/{guid}".to_owned(),
                "  DELETE https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/directories/{guid}".to_owned(),
                "  GET    https://entitlements-service.cfapps.eu10.hana.ondemand.com/entitlements/v1/assignments".to_owned(),
                "  GET    https://entitlements-service.cfapps.eu10.hana.ondemand.com/entitlements/v1/globalAccountAssignments".to_owned(),
                "  POST   https://accounts-service.cfapps.eu10.hana.ondemand.com/oauth/token".to_owned(),
            ],
            false,
        );
    }

    let mut method: Option<String> = None;
    let mut include_headers = false;
    let mut data: Option<String> = None;
    let mut url: Option<String> = None;
    let mut idx = 0;

    while idx < args.len() {
        let arg = args[idx].as_str();
        match arg {
            "-s" | "--silent" | "-S" | "--show-error" | "-sS" | "-k" | "--insecure" | "-L"
            | "--location" | "-v" | "--verbose" => {
                idx += 1;
            }
            "-i" | "--include" => {
                include_headers = true;
                idx += 1;
            }
            "-si" | "-is" => {
                include_headers = true;
                idx += 1;
            }
            "-X" | "--request" => {
                if let Some(m) = args.get(idx + 1) {
                    method = Some(m.clone());
                    idx += 2;
                } else {
                    return (
                        1,
                        vec!["curl: option -X requires an HTTP method argument".to_owned()],
                        false,
                    );
                }
            }
            "-H" | "--header" | "-u" | "--user" => {
                // Accept headers / basic auth cleanly in the sandbox
                idx += 2;
            }
            "-d" | "--data" | "--data-raw" | "--data-binary" | "--data-urlencode" => {
                if let Some(payload) = args.get(idx + 1) {
                    if let Some(file_ref) = payload.strip_prefix('@') {
                        if let Some(ws_file) = files.iter().find(|f| {
                            f.name == file_ref || f.name.ends_with(&format!("/{file_ref}"))
                        }) {
                            data = Some(ws_file.content.clone());
                        } else {
                            return (
                                1,
                                vec![format!(
                                    "curl: workspace file '{file_ref}' not found for -d @{file_ref}"
                                )],
                                false,
                            );
                        }
                    } else {
                        data = Some(payload.clone());
                    }
                    idx += 2;
                } else {
                    return (
                        1,
                        vec!["curl: option -d requires a data payload argument".to_owned()],
                        false,
                    );
                }
            }
            "--url" => {
                if let Some(u) = args.get(idx + 1) {
                    url = Some(u.clone());
                    idx += 2;
                } else {
                    return (
                        1,
                        vec!["curl: option --url requires a URL".to_owned()],
                        false,
                    );
                }
            }
            other if other.starts_with("-X") && other.len() > 2 => {
                method = Some(other[2..].to_owned());
                idx += 1;
            }
            other if other.starts_with("--request=") => {
                method = Some(other["--request=".len()..].to_owned());
                idx += 1;
            }
            other if other.starts_with("--data=") => {
                data = Some(other["--data=".len()..].to_owned());
                idx += 1;
            }
            other if other.starts_with('-') => {
                idx += 1;
            }
            other => {
                if url.is_none() {
                    url = Some(other.to_owned());
                }
                idx += 1;
            }
        }
    }

    let Some(target_url) = url else {
        return (
            1,
            vec!["curl: missing request URL. Run 'curl --help' for supported SAP Cloud Management service on SAP platform endpoints.".to_owned()],
            false,
        );
    };

    let resolved_method = method.unwrap_or_else(|| {
        if data.is_some() {
            "POST".to_owned()
        } else {
            "GET".to_owned()
        }
    });

    let resp = handle_cis_request(&resolved_method, &target_url, data.as_deref(), topology);
    let pretty = serde_json::to_string_pretty(&resp.body).unwrap_or_else(|_| "{}".to_owned());

    let mut lines = Vec::new();
    if include_headers {
        lines.push(format!("HTTP/1.1 {} {}", resp.status, resp.reason));
        for (k, v) in &resp.headers {
            lines.push(format!("{k}: {v}"));
        }
        lines.push(String::new());
    }
    lines.extend(pretty.lines().map(str::to_owned));

    let exit_code = if resp.status < 400 { 0 } else { 1 };
    (exit_code, lines, !include_headers)
}
