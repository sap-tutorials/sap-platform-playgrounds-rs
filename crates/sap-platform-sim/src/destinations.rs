//! Destination Service and Cloud Connector virtual-to-internal host resolver
//! for SAP Business AI Platform.

use crate::topology::{CloudConnectorMapping, DestinationEntry, PlatformTopology};
use sap_playground_core::{DiagnosticSeverity, PlaygroundDiagnostic, WorkspaceFile};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DestinationResolution {
    pub found: bool,
    pub destination_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authentication: Option<String>,
    #[serde(default)]
    pub auth_strategy_trace: Vec<String>,
    pub cloud_connector_matched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_internal_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_connector_mapping: Option<CloudConnectorMapping>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Flexible parser supporting both SAP Destination export keys (`Name`, `URL`, `ProxyType`)
/// and camelCase JSON keys (`name`, `url`, `proxyType`).
#[derive(Debug, Deserialize)]
struct RawDestination {
    #[serde(alias = "Name")]
    name: String,
    #[serde(alias = "URL", alias = "Url")]
    url: String,
    #[serde(default, alias = "Type", alias = "destinationType")]
    destination_type: Option<String>,
    #[serde(default, alias = "ProxyType", alias = "proxyType")]
    proxy_type: Option<String>,
    #[serde(default, alias = "Authentication")]
    authentication: Option<String>,
    #[serde(default, alias = "Description")]
    description: Option<String>,
    #[serde(
        default,
        alias = "CloudConnectorLocationId",
        alias = "cloudConnectorLocationId"
    )]
    cloud_connector_location_id: Option<String>,
    #[serde(default)]
    properties: BTreeMap<String, String>,
}

impl From<RawDestination> for DestinationEntry {
    fn from(raw: RawDestination) -> Self {
        DestinationEntry {
            name: raw.name,
            url: raw.url,
            destination_type: raw.destination_type.unwrap_or_else(|| "HTTP".to_owned()),
            proxy_type: raw.proxy_type.unwrap_or_else(|| "Internet".to_owned()),
            authentication: raw
                .authentication
                .unwrap_or_else(|| "NoAuthentication".to_owned()),
            description: raw.description,
            cloud_connector_location_id: raw.cloud_connector_location_id,
            properties: raw.properties,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DestinationBundle {
    #[serde(default)]
    destinations: Vec<RawDestination>,
    #[serde(default)]
    cloud_connector_mappings: Vec<CloudConnectorMapping>,
}

/// Parses any `destinations.json` file in the workspace and merges entries into `topology`.
pub fn merge_workspace_destinations(
    files: &[WorkspaceFile],
    topology: &mut PlatformTopology,
    diagnostics: &mut Vec<PlaygroundDiagnostic>,
) {
    for file in files {
        let lower = file.name.to_ascii_lowercase();
        if !(lower == "destinations.json" || lower.ends_with("/destinations.json")) {
            continue;
        }
        let trimmed = file.content.trim();
        if trimmed.is_empty() {
            continue;
        }

        let parsed: Result<(Vec<DestinationEntry>, Vec<CloudConnectorMapping>), serde_json::Error> =
            if trimmed.starts_with('[') {
                serde_json::from_str::<Vec<RawDestination>>(trimmed).map(|list| {
                    (
                        list.into_iter().map(DestinationEntry::from).collect(),
                        Vec::new(),
                    )
                })
            } else {
                serde_json::from_str::<DestinationBundle>(trimmed).map(|b| {
                    (
                        b.destinations
                            .into_iter()
                            .map(DestinationEntry::from)
                            .collect(),
                        b.cloud_connector_mappings,
                    )
                })
            };

        match parsed {
            Ok((dests, mappings)) => {
                for dest in dests {
                    if dest.url.trim().is_empty() {
                        diagnostics.push(PlaygroundDiagnostic {
                            code: "DEST002".to_owned(),
                            severity: DiagnosticSeverity::Warning,
                            message: format!(
                                "Destination '{}' has an empty URL in {}",
                                dest.name, file.name
                            ),
                            file: file.name.clone(),
                            line: 1,
                            column: 1,
                            end_line: None,
                            end_column: None,
                            quick_fix: None,
                        });
                    }
                    if let Some(existing) = topology
                        .destinations
                        .iter_mut()
                        .find(|d| d.name.eq_ignore_ascii_case(&dest.name))
                    {
                        *existing = dest;
                    } else {
                        topology.destinations.push(dest);
                    }
                }
                for mapping in mappings {
                    if let Some(existing) = topology.cloud_connector_mappings.iter_mut().find(|m| {
                        m.virtual_host.eq_ignore_ascii_case(&mapping.virtual_host)
                            && m.virtual_port == mapping.virtual_port
                            && m.location_id == mapping.location_id
                    }) {
                        *existing = mapping;
                    } else {
                        topology.cloud_connector_mappings.push(mapping);
                    }
                }
            }
            Err(err) => {
                diagnostics.push(PlaygroundDiagnostic {
                    code: "DEST001".to_owned(),
                    severity: DiagnosticSeverity::Error,
                    message: format!("Invalid destinations.json syntax: {err}"),
                    file: file.name.clone(),
                    line: err.line().max(1),
                    column: err.column().max(1),
                    end_line: None,
                    end_column: None,
                    quick_fix: None,
                });
            }
        }
    }
}

/// Resolves a destination by name against `topology.destinations` and `topology.cloud_connector_mappings`.
pub fn resolve_destination(topology: &PlatformTopology, name: &str) -> DestinationResolution {
    resolve_destination_in_list(
        name,
        &topology.destinations,
        &topology.cloud_connector_mappings,
    )
}

/// Resolves a destination by name against explicit destination and Cloud Connector slices.
pub fn resolve_destination_in_list(
    name: &str,
    destinations: &[DestinationEntry],
    cloud_connector_mappings: &[CloudConnectorMapping],
) -> DestinationResolution {
    let found = destinations.iter().find(|d| d.name == name).or_else(|| {
        destinations
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(name))
    });

    let Some(dest) = found else {
        return DestinationResolution {
            found: false,
            destination_name: name.to_owned(),
            url: None,
            proxy_type: None,
            authentication: None,
            auth_strategy_trace: vec![format!(
                "Destination '{name}' was not found in Destination service on SAP platform."
            )],
            cloud_connector_matched: false,
            resolved_internal_url: None,
            cloud_connector_mapping: None,
            warnings: vec![format!("Unknown destination '{name}'")],
        };
    };

    let mut trace = Vec::new();
    let mut warnings = Vec::new();

    // Trace authentication strategy
    match dest.authentication.as_str() {
        "NoAuthentication" => {
            trace.push("Auth strategy: NoAuthentication — forwarding request without Authorization header.".to_owned());
        }
        "BasicAuthentication" => {
            trace.push("Auth strategy: BasicAuthentication — injecting simulated Basic credentials from Destination service.".to_owned());
        }
        "OAuth2ClientCredentials" => {
            trace.push("Auth strategy: OAuth2ClientCredentials — acquiring technical client token from OAuth 2.0 service on SAP platform (simulated-sandbox-token).".to_owned());
        }
        "OAuth2UserTokenExchange" => {
            trace.push("Auth strategy: OAuth2UserTokenExchange — exchanging caller JWT via OAuth 2.0 service on SAP platform for downstream audience.".to_owned());
        }
        "PrincipalPropagation" => {
            trace.push("Auth strategy: PrincipalPropagation — propagating authenticated user identity via short-lived X.509 certificate through Cloud Connector.".to_owned());
        }
        other => {
            trace.push(format!(
                "Auth strategy: {other} — applying configured destination authentication."
            ));
        }
    }

    // Trace connectivity (Internet vs OnPremise Cloud Connector)
    let mut cloud_connector_matched = false;
    let mut resolved_internal_url = None;
    let mut matched_mapping = None;

    if dest.proxy_type.eq_ignore_ascii_case("OnPremise") {
        let (scheme, host, port, rest) = split_url(&dest.url);
        let mapping = cloud_connector_mappings.iter().find(|m| {
            let host_ok = m.virtual_host.eq_ignore_ascii_case(&host);
            let port_ok = port.map(|p| p == m.virtual_port).unwrap_or(true);
            let loc_ok = match (&dest.cloud_connector_location_id, &m.location_id) {
                (Some(dl), Some(ml)) => dl.eq_ignore_ascii_case(ml),
                (None, _) => true,
                (Some(_), None) => false,
            };
            host_ok && port_ok && loc_ok
        });

        if let Some(m) = mapping {
            cloud_connector_matched = true;
            let internal_scheme = m.protocol.to_ascii_lowercase();
            let resolved = format!(
                "{internal_scheme}://{}:{}{rest}",
                m.internal_host, m.internal_port
            );
            trace.push(format!(
                "ProxyType: OnPremise — matched Cloud Connector tunnel (location={}) mapping {scheme}://{}:{} -> {resolved}.",
                m.location_id.as_deref().unwrap_or("default"),
                m.virtual_host,
                m.virtual_port
            ));
            resolved_internal_url = Some(resolved);
            matched_mapping = Some(m.clone());
        } else {
            let msg = format!(
                "OnPremise destination '{}' targets virtual host '{host}' (port {:?}, location {:?}), but no matching Cloud Connector mapping exists.",
                dest.name, port, dest.cloud_connector_location_id
            );
            trace.push(format!(
                "ProxyType: OnPremise — Cloud Connector resolution failed: {msg}"
            ));
            warnings.push(msg);
        }
    } else {
        trace.push(format!(
            "ProxyType: Internet — routing directly to {}.",
            dest.url
        ));
    }

    DestinationResolution {
        found: true,
        destination_name: dest.name.clone(),
        url: Some(dest.url.clone()),
        proxy_type: Some(dest.proxy_type.clone()),
        authentication: Some(dest.authentication.clone()),
        auth_strategy_trace: trace,
        cloud_connector_matched,
        resolved_internal_url,
        cloud_connector_mapping: matched_mapping,
        warnings,
    }
}

/// Pure-Rust minimal URL splitter returning `(scheme, host, optional_port, path_and_query)`.
fn split_url(url: &str) -> (&str, String, Option<u16>, &str) {
    let (scheme, after_scheme) = match url.split_once("://") {
        Some((s, rest)) => (s, rest),
        None => ("https", url),
    };
    let (authority, rest) = match after_scheme.find('/') {
        Some(idx) => (&after_scheme[..idx], &after_scheme[idx..]),
        None => (after_scheme, ""),
    };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => match p.parse::<u16>() {
            Ok(num) => (h.to_owned(), Some(num)),
            Err(_) => (authority.to_owned(), None),
        },
        None => (authority.to_owned(), None),
    };
    (scheme, host, port, rest)
}
