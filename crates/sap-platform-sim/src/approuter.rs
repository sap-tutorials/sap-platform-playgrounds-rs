//! `xs-app.json` Application Router route compiler, validator, and step-by-step debugger
//! for SAP Business AI Platform.

use crate::destinations::{DestinationResolution, resolve_destination_in_list};
use crate::security::{SimulatedJwt, resolve_xsappname};
use crate::topology::{CloudConnectorMapping, DestinationEntry, PlatformTopology};
use regex::RegexBuilder;
use sap_playground_core::{DiagnosticSeverity, PlaygroundDiagnostic};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum XsAppScopeValue {
    Single(String),
    List(Vec<String>),
}

impl XsAppScopeValue {
    pub fn as_vec(&self) -> Vec<String> {
        match self {
            Self::Single(s) => vec![s.clone()],
            Self::List(list) => list.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum XsAppScope {
    Single(String),
    List(Vec<String>),
    ByMethod(BTreeMap<String, XsAppScopeValue>),
}

impl XsAppScope {
    pub fn required_for_method(&self, method: &str) -> Vec<String> {
        match self {
            Self::Single(s) => vec![s.clone()],
            Self::List(list) => list.clone(),
            Self::ByMethod(map) => {
                let upper = method.to_ascii_uppercase();
                if let Some(val) = map
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&upper))
                    .map(|(_, v)| v)
                {
                    val.as_vec()
                } else if let Some(val) = map
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("default"))
                    .map(|(_, v)| v)
                {
                    val.as_vec()
                } else {
                    Vec::new()
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XsAppRoute {
    pub source: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub destination: Option<String>,
    #[serde(default, rename = "localDir")]
    pub local_dir: Option<String>,
    #[serde(default)]
    pub service: Option<String>,
    #[serde(default, rename = "authenticationType")]
    pub authentication_type: Option<String>,
    #[serde(default)]
    pub scope: Option<XsAppScope>,
    #[serde(default, rename = "csrfProtection")]
    pub csrf_protection: Option<bool>,
    #[serde(default, rename = "cacheControl")]
    pub cache_control: Option<String>,
    #[serde(default, rename = "httpHeaders")]
    pub http_headers: Option<Vec<BTreeMap<String, String>>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XsAppLogout {
    #[serde(default, rename = "logoutEndpoint")]
    pub logout_endpoint: Option<String>,
    #[serde(default, rename = "logoutPage")]
    pub logout_page: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XsAppDoc {
    #[serde(default, rename = "welcomeFile")]
    pub welcome_file: Option<String>,
    #[serde(default, rename = "authenticationMethod")]
    pub authentication_method: Option<String>,
    #[serde(default)]
    pub logout: Option<XsAppLogout>,
    #[serde(default)]
    pub routes: Vec<XsAppRoute>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RouteMatchStep {
    pub route_index: usize,
    pub source: String,
    pub matched: bool,
    pub reason: String,
    #[serde(default)]
    pub captures: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppRouterEvalResult {
    pub status: u16,
    pub decision: String,
    pub method: String,
    pub original_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_route_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewritten_target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_destination: Option<DestinationResolution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authentication_type: Option<String>,
    #[serde(default)]
    pub required_scopes: Vec<String>,
    #[serde(default)]
    pub granted_scopes: Vec<String>,
    #[serde(default)]
    pub missing_scopes: Vec<String>,
    pub csrf_protection: bool,
    #[serde(default)]
    pub steps: Vec<RouteMatchStep>,
    #[serde(default)]
    pub trace: Vec<String>,
}

const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// Parses and validates `xs-app.json`, checking regex safety and destination references.
pub fn parse_and_validate_xs_app(
    file_name: &str,
    content: &str,
    destinations: &[DestinationEntry],
) -> (Option<XsAppDoc>, Vec<PlaygroundDiagnostic>) {
    let mut diagnostics = Vec::new();
    let doc: XsAppDoc = match serde_json::from_str(content) {
        Ok(d) => d,
        Err(err) => {
            diagnostics.push(PlaygroundDiagnostic {
                code: "APPROUTER001".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: format!("Invalid xs-app.json JSON syntax: {err}"),
                file: file_name.to_owned(),
                line: err.line().max(1),
                column: err.column().max(1),
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
            return (None, diagnostics);
        }
    };

    if doc.routes.is_empty() {
        diagnostics.push(PlaygroundDiagnostic {
            code: "APPROUTER007".to_owned(),
            severity: DiagnosticSeverity::Warning,
            message: "xs-app.json defines an empty 'routes' array; all requests will return 404."
                .to_owned(),
            file: file_name.to_owned(),
            line: 1,
            column: 1,
            end_line: None,
            end_column: None,
            quick_fix: None,
        });
    }

    for (idx, route) in doc.routes.iter().enumerate() {
        let (line, col) = find_token_pos(content, &route.source);

        if let Err(err) = RegexBuilder::new(&route.source)
            .size_limit(REGEX_SIZE_LIMIT)
            .build()
        {
            diagnostics.push(PlaygroundDiagnostic {
                code: "APPROUTER002".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: format!(
                    "Route #{idx} has an invalid source regex '{}': {err}",
                    route.source
                ),
                file: file_name.to_owned(),
                line,
                column: col,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
        }

        if let Some(ref dest_name) = route.destination {
            let exists = destinations
                .iter()
                .any(|d| d.name == *dest_name || d.name.eq_ignore_ascii_case(dest_name));
            if !exists {
                let (d_line, d_col) = find_token_pos(content, dest_name);
                diagnostics.push(PlaygroundDiagnostic {
                    code: "APPROUTER003".to_owned(),
                    severity: DiagnosticSeverity::Warning,
                    message: format!(
                        "Route #{idx} references destination '{dest_name}', which is not configured in Destination service on SAP platform."
                    ),
                    file: file_name.to_owned(),
                    line: d_line,
                    column: d_col,
                    end_line: None,
                    end_column: None,
                    quick_fix: None,
                });
            }
        }

        if route.destination.is_none() && route.local_dir.is_none() && route.service.is_none() {
            diagnostics.push(PlaygroundDiagnostic {
                code: "APPROUTER004".to_owned(),
                severity: DiagnosticSeverity::Warning,
                message: format!(
                    "Route #{idx} ('{}') specifies none of 'destination', 'localDir', or 'service'.",
                    route.source
                ),
                file: file_name.to_owned(),
                line,
                column: col,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
        }

        if let Some(ref auth) = route.authentication_type
            && !matches!(auth.as_str(), "xsuaa" | "none" | "basic")
        {
            let (a_line, a_col) = find_token_pos(content, auth);
            diagnostics.push(PlaygroundDiagnostic {
                code: "APPROUTER005".to_owned(),
                severity: DiagnosticSeverity::Warning,
                message: format!(
                    "Route #{idx} has unrecognized authenticationType '{auth}'. Expected 'xsuaa', 'none', or 'basic'."
                ),
                file: file_name.to_owned(),
                line: a_line,
                column: a_col,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
        }

        if route.csrf_protection == Some(false)
            && route.authentication_type.as_deref().unwrap_or("xsuaa") != "none"
        {
            diagnostics.push(PlaygroundDiagnostic {
                code: "APPROUTER006".to_owned(),
                severity: DiagnosticSeverity::Info,
                message: format!(
                    "Route #{idx} ('{}') disables csrfProtection on an authenticated route.",
                    route.source
                ),
                file: file_name.to_owned(),
                line,
                column: col,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
        }
    }

    (Some(doc), diagnostics)
}

/// Evaluates an incoming HTTP request against `xs-app.json` routes and a destination slice.
pub fn evaluate_route(
    xs_app: &XsAppDoc,
    method: &str,
    path: &str,
    jwt: Option<&SimulatedJwt>,
    destinations: &[DestinationEntry],
) -> AppRouterEvalResult {
    evaluate_route_internal(xs_app, method, path, jwt, destinations, &[])
}

/// Evaluates an incoming HTTP request against `xs-app.json` using the full `PlatformTopology`
/// (including Cloud Connector mappings for `OnPremise` destinations).
pub fn evaluate_route_with_topology(
    xs_app: &XsAppDoc,
    method: &str,
    path: &str,
    jwt: Option<&SimulatedJwt>,
    topology: &PlatformTopology,
) -> AppRouterEvalResult {
    evaluate_route_internal(
        xs_app,
        method,
        path,
        jwt,
        &topology.destinations,
        &topology.cloud_connector_mappings,
    )
}

fn evaluate_route_internal(
    xs_app: &XsAppDoc,
    method: &str,
    path: &str,
    jwt: Option<&SimulatedJwt>,
    destinations: &[DestinationEntry],
    cloud_connector_mappings: &[CloudConnectorMapping],
) -> AppRouterEvalResult {
    let method_upper = method.trim().to_ascii_uppercase();
    let method_upper = if method_upper.is_empty() {
        "GET".to_owned()
    } else {
        method_upper
    };

    let mut effective_path = path.to_owned();
    let mut trace = vec![format!(
        "AppRouter received {method_upper} {path} (authenticationMethod={}).",
        xs_app.authentication_method.as_deref().unwrap_or("route")
    )];

    if effective_path == "/"
        && let Some(ref wf) = xs_app.welcome_file
    {
        let has_root_route = xs_app.routes.iter().any(|r| {
            RegexBuilder::new(&r.source)
                .size_limit(REGEX_SIZE_LIMIT)
                .build()
                .is_ok_and(|re| re.is_match("/"))
        });
        if !has_root_route {
            let normalized = if wf.starts_with('/') {
                wf.clone()
            } else {
                format!("/{wf}")
            };
            trace.push(format!(
                "No direct '/' route matched; applying welcomeFile -> '{normalized}'."
            ));
            effective_path = normalized;
        }
    }

    let mut steps = Vec::new();
    let granted_scopes = jwt.map(|j| j.scopes.clone()).unwrap_or_default();
    let xsappname = jwt.map(|j| j.xsappname.as_str()).unwrap_or("sandbox-app");

    // Step 0: Check AppRouter built-in logout configuration (`logout.logoutEndpoint`)
    if let Some(ref logout_cfg) = xs_app.logout
        && let Some(ref endpoint) = logout_cfg.logout_endpoint
    {
        let norm_ep = normalize_logout_path(endpoint);
        let norm_req = normalize_logout_path(&effective_path);
        if !norm_ep.is_empty() && norm_req.eq_ignore_ascii_case(&norm_ep) {
            let logout_page = logout_cfg
                .logout_page
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("/")
                .to_owned();
            trace.push(format!(
                "Logout endpoint '{endpoint}' matched; terminating AppRouter session -> 302 Redirect to '{logout_page}'."
            ));
            return AppRouterEvalResult {
                status: 302,
                decision: "302 Logout Redirect".to_owned(),
                method: method_upper,
                original_path: path.to_owned(),
                matched_route_index: None,
                rewritten_target: Some(logout_page),
                target_type: Some("logout".to_owned()),
                destination_name: None,
                resolved_destination: None,
                local_dir: None,
                service: None,
                authentication_type: Some("none".to_owned()),
                required_scopes: Vec::new(),
                granted_scopes,
                missing_scopes: Vec::new(),
                csrf_protection: false,
                steps,
                trace,
            };
        }
    }

    for (idx, route) in xs_app.routes.iter().enumerate() {
        let re = match RegexBuilder::new(&route.source)
            .size_limit(REGEX_SIZE_LIMIT)
            .build()
        {
            Ok(r) => r,
            Err(err) => {
                steps.push(RouteMatchStep {
                    route_index: idx,
                    source: route.source.clone(),
                    matched: false,
                    reason: format!("Invalid regex: {err}"),
                    captures: Vec::new(),
                });
                continue;
            }
        };

        let Some(caps) = re.captures(&effective_path) else {
            steps.push(RouteMatchStep {
                route_index: idx,
                source: route.source.clone(),
                matched: false,
                reason: "Path did not match source regex".to_owned(),
                captures: Vec::new(),
            });
            continue;
        };

        let captured_groups: Vec<String> = (1..caps.len())
            .map(|g| {
                caps.get(g)
                    .map(|m| m.as_str().to_owned())
                    .unwrap_or_default()
            })
            .collect();

        steps.push(RouteMatchStep {
            route_index: idx,
            source: route.source.clone(),
            matched: true,
            reason: "Matched source regex".to_owned(),
            captures: captured_groups.clone(),
        });

        trace.push(format!(
            "Route #{idx} matched regex '{}' (captures: {:?}).",
            route.source, captured_groups
        ));

        let rewritten_target = match &route.target {
            Some(tpl) => {
                let rewritten = expand_target_template(tpl, &caps);
                trace.push(format!("Rewrote target '{tpl}' -> '{rewritten}'."));
                rewritten
            }
            None => {
                trace.push(format!(
                    "No target template defined; forwarding original path '{effective_path}'."
                ));
                effective_path.clone()
            }
        };

        let auth_type = route.authentication_type.clone().unwrap_or_else(|| {
            if xs_app
                .authentication_method
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("none"))
            {
                "none".to_owned()
            } else {
                "xsuaa".to_owned()
            }
        });

        let csrf_protection = route
            .csrf_protection
            .unwrap_or_else(|| !auth_type.eq_ignore_ascii_case("none"));

        let raw_required_scopes = route
            .scope
            .as_ref()
            .map(|s| s.required_for_method(&method_upper))
            .unwrap_or_default();
        let required_scopes: Vec<String> = raw_required_scopes
            .iter()
            .map(|s| resolve_xsappname(s, xsappname))
            .collect();

        let (target_type, destination_name, local_dir, service) =
            if let Some(ref d) = route.destination {
                (Some("destination".to_owned()), Some(d.clone()), None, None)
            } else if let Some(ref l) = route.local_dir {
                (Some("localDir".to_owned()), None, Some(l.clone()), None)
            } else if let Some(ref s) = route.service {
                (Some("service".to_owned()), None, None, Some(s.clone()))
            } else {
                (None, None, None, None)
            };

        // Step A: Authentication check
        if !auth_type.eq_ignore_ascii_case("none") {
            let is_authenticated = jwt.is_some_and(|j| !j.anonymous && !j.token.is_empty());
            if !is_authenticated {
                trace.push(format!(
                    "Authentication check failed: route requires authenticationType='{auth_type}' via OAuth 2.0 service on SAP platform, but caller is anonymous -> 401 Unauthorized."
                ));
                return AppRouterEvalResult {
                    status: 401,
                    decision: "401 Unauthorized".to_owned(),
                    method: method_upper,
                    original_path: path.to_owned(),
                    matched_route_index: Some(idx),
                    rewritten_target: Some(rewritten_target),
                    target_type,
                    destination_name,
                    resolved_destination: None,
                    local_dir,
                    service,
                    authentication_type: Some(auth_type),
                    required_scopes,
                    granted_scopes,
                    missing_scopes: Vec::new(),
                    csrf_protection,
                    steps,
                    trace,
                };
            }
            trace.push(format!(
                "Authentication check passed for user '{}' (authenticationType='{auth_type}').",
                jwt.map(|j| j.user.as_str()).unwrap_or("unknown")
            ));
        } else {
            trace.push("Authentication bypassed (authenticationType='none').".to_owned());
        }

        // Step B: Scope authorization check (OR semantics across array of scopes per SAP AppRouter spec)
        if !required_scopes.is_empty() {
            let has_any = required_scopes.iter().any(|req| {
                granted_scopes.iter().any(|g| {
                    g == req
                        || g.eq_ignore_ascii_case(req)
                        || req
                            .split_once('.')
                            .is_some_and(|(_, short)| g.ends_with(&format!(".{short}")))
                })
            });
            if !has_any {
                let missing = required_scopes.clone();
                trace.push(format!(
                    "Scope check failed: caller lacks required scope(s) {:?} (granted: {:?}) -> 403 Forbidden.",
                    missing, granted_scopes
                ));
                return AppRouterEvalResult {
                    status: 403,
                    decision: "403 Forbidden".to_owned(),
                    method: method_upper,
                    original_path: path.to_owned(),
                    matched_route_index: Some(idx),
                    rewritten_target: Some(rewritten_target),
                    target_type,
                    destination_name,
                    resolved_destination: None,
                    local_dir,
                    service,
                    authentication_type: Some(auth_type),
                    required_scopes,
                    granted_scopes,
                    missing_scopes: missing,
                    csrf_protection,
                    steps,
                    trace,
                };
            }
            trace.push(format!(
                "Scope check passed: required {:?} satisfied by granted scopes.",
                required_scopes
            ));
        } else {
            trace.push("No route-level scope restrictions configured.".to_owned());
        }

        // Step C: Resolve destination / localDir / service
        if let Some(ref dest_name) = destination_name {
            let resolution =
                resolve_destination_in_list(dest_name, destinations, cloud_connector_mappings);
            for line in &resolution.auth_strategy_trace {
                trace.push(line.clone());
            }
            if !resolution.found {
                trace.push(format!(
                    "Destination '{dest_name}' could not be resolved -> 502 Destination Not Found."
                ));
                return AppRouterEvalResult {
                    status: 502,
                    decision: "502 Destination Not Found".to_owned(),
                    method: method_upper,
                    original_path: path.to_owned(),
                    matched_route_index: Some(idx),
                    rewritten_target: Some(rewritten_target),
                    target_type,
                    destination_name,
                    resolved_destination: Some(resolution),
                    local_dir,
                    service,
                    authentication_type: Some(auth_type),
                    required_scopes,
                    granted_scopes,
                    missing_scopes: Vec::new(),
                    csrf_protection,
                    steps,
                    trace,
                };
            }
            let forward_base = resolution
                .resolved_internal_url
                .as_deref()
                .or(resolution.url.as_deref())
                .unwrap_or("");
            let sep = if rewritten_target.starts_with('/') || forward_base.ends_with('/') {
                ""
            } else {
                "/"
            };
            trace.push(format!(
                "200 Forward -> destination '{dest_name}' ({forward_base}{sep}{rewritten_target})."
            ));
            return AppRouterEvalResult {
                status: 200,
                decision: "200 Forward".to_owned(),
                method: method_upper,
                original_path: path.to_owned(),
                matched_route_index: Some(idx),
                rewritten_target: Some(rewritten_target),
                target_type,
                destination_name,
                resolved_destination: Some(resolution),
                local_dir,
                service,
                authentication_type: Some(auth_type),
                required_scopes,
                granted_scopes,
                missing_scopes: Vec::new(),
                csrf_protection,
                steps,
                trace,
            };
        }

        if let Some(ref dir) = local_dir {
            trace.push(format!(
                "200 Forward -> static localDir '{dir}' serving '{rewritten_target}'."
            ));
        } else if let Some(ref svc) = service {
            trace.push(format!(
                "200 Forward -> bound platform service '{svc}' path '{rewritten_target}'."
            ));
        } else {
            trace.push("200 Forward -> matched route with no explicit target backend.".to_owned());
        }

        return AppRouterEvalResult {
            status: 200,
            decision: "200 Forward".to_owned(),
            method: method_upper,
            original_path: path.to_owned(),
            matched_route_index: Some(idx),
            rewritten_target: Some(rewritten_target),
            target_type,
            destination_name,
            resolved_destination: None,
            local_dir,
            service,
            authentication_type: Some(auth_type),
            required_scopes,
            granted_scopes,
            missing_scopes: Vec::new(),
            csrf_protection,
            steps,
            trace,
        };
    }

    trace.push(format!(
        "No route in xs-app.json matched '{effective_path}' -> 404 No Matching Route."
    ));
    AppRouterEvalResult {
        status: 404,
        decision: "404 No Matching Route".to_owned(),
        method: method_upper,
        original_path: path.to_owned(),
        matched_route_index: None,
        rewritten_target: None,
        target_type: None,
        destination_name: None,
        resolved_destination: None,
        local_dir: None,
        service: None,
        authentication_type: None,
        required_scopes: Vec::new(),
        granted_scopes,
        missing_scopes: Vec::new(),
        csrf_protection: false,
        steps,
        trace,
    }
}

fn expand_target_template(template: &str, caps: &regex::Captures<'_>) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'{'
                && let Some(end) = template[i + 2..].find('}')
            {
                let inner = &template[i + 2..i + 2 + end];
                if let Ok(group_idx) = inner.parse::<usize>() {
                    if let Some(m) = caps.get(group_idx) {
                        out.push_str(m.as_str());
                    }
                    i = i + 2 + end + 1;
                    continue;
                }
            }
            if bytes[i + 1].is_ascii_digit() {
                let mut j = i + 1;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if let Ok(group_idx) = template[i + 1..j].parse::<usize>() {
                    if let Some(m) = caps.get(group_idx) {
                        out.push_str(m.as_str());
                    }
                    i = j;
                    continue;
                }
            }
        }
        let ch = template[i..].chars().next().unwrap_or_default();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn normalize_logout_path(p: &str) -> String {
    let trimmed = p.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("/{trimmed}")
    };
    if with_slash.len() > 1 {
        with_slash.trim_end_matches('/').to_owned()
    } else {
        with_slash
    }
}

fn find_token_pos(content: &str, needle: &str) -> (usize, usize) {
    if needle.is_empty() {
        return (1, 1);
    }
    for (idx, line) in content.lines().enumerate() {
        if let Some(pos) = line.find(needle) {
            return (idx + 1, pos + 1);
        }
    }
    (1, 1)
}
