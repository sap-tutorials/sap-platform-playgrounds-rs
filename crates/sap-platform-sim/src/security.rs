//! `xs-security.json` validator and local simulated OAuth 2.0 / XSUAA JWT minter
//! for OAuth 2.0 service on SAP platform.

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sap_playground_core::{DiagnosticSeverity, PlaygroundDiagnostic, QuickFix, TextEdit};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XsScope {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "grant-as-authority-to-apps")]
    pub grant_as_authority_to_apps: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XsRoleTemplate {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "scope-references")]
    pub scope_references: Vec<String>,
    #[serde(default, rename = "attribute-references")]
    pub attribute_references: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XsRoleCollection {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "role-template-references")]
    pub role_template_references: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XsOAuth2Config {
    #[serde(default, rename = "redirect-uris")]
    pub redirect_uris: Vec<String>,
    #[serde(default, rename = "token-validity")]
    pub token_validity: Option<u64>,
    #[serde(default, rename = "credential-types")]
    pub credential_types: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct XsSecurityDoc {
    #[serde(default)]
    pub xsappname: Option<String>,
    #[serde(default, rename = "tenant-mode")]
    pub tenant_mode: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub scopes: Vec<XsScope>,
    #[serde(default, rename = "role-templates")]
    pub role_templates: Vec<XsRoleTemplate>,
    #[serde(default, rename = "role-collections")]
    pub role_collections: Vec<XsRoleCollection>,
    #[serde(default, rename = "oauth2-configuration")]
    pub oauth2_configuration: Option<XsOAuth2Config>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulatedJwt {
    pub token: String,
    pub persona: String,
    pub user: String,
    pub xsappname: String,
    pub anonymous: bool,
    pub scopes: Vec<String>,
    pub role_templates: Vec<String>,
    pub header: serde_json::Value,
    pub claims: serde_json::Value,
}

const VALID_TENANT_MODES: [&str; 3] = ["dedicated", "shared", "external"];

/// Parses and validates `xs-security.json`, returning structured diagnostics.
pub fn parse_and_validate_xs_security(
    file_name: &str,
    content: &str,
) -> (Option<XsSecurityDoc>, Vec<PlaygroundDiagnostic>) {
    let mut diagnostics = Vec::new();
    let doc: XsSecurityDoc = match serde_json::from_str(content) {
        Ok(d) => d,
        Err(err) => {
            diagnostics.push(PlaygroundDiagnostic {
                code: "XSUAA001".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: format!("Invalid xs-security.json JSON syntax: {err}"),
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

    // 1. Validate xsappname
    match doc.xsappname.as_deref().map(str::trim) {
        None | Some("") => {
            diagnostics.push(PlaygroundDiagnostic {
                code: "XSUAA002".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: "Missing required 'xsappname' in xs-security.json for OAuth 2.0 service on SAP platform.".to_owned(),
                file: file_name.to_owned(),
                line: 1,
                column: 1,
                end_line: None,
                end_column: None,
                quick_fix: Some(QuickFix {
                    title: "Add default 'xsappname' property".to_owned(),
                    edits: vec![TextEdit {
                        file: file_name.to_owned(),
                        start_line: 1,
                        start_col: 2,
                        end_line: 1,
                        end_col: 2,
                        replacement: "\n  \"xsappname\": \"sandbox-app\",".to_owned(),
                    }],
                }),
            });
        }
        Some(name) if name.contains(' ') => {
            let (line, col) = find_token_pos(content, name);
            diagnostics.push(PlaygroundDiagnostic {
                code: "XSUAA002".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: format!(
                    "Invalid xsappname '{name}': spaces are not allowed in OAuth 2.0 service on SAP platform application names."
                ),
                file: file_name.to_owned(),
                line,
                column: col,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
        }
        _ => {}
    }

    // 2. Validate tenant-mode
    match doc.tenant_mode.as_deref().map(str::trim) {
        None | Some("") => {
            diagnostics.push(PlaygroundDiagnostic {
                code: "XSUAA004".to_owned(),
                severity: DiagnosticSeverity::Warning,
                message: "Missing 'tenant-mode' in xs-security.json; recommend setting \"dedicated\" or \"shared\".".to_owned(),
                file: file_name.to_owned(),
                line: 1,
                column: 1,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
        }
        Some(mode) if !VALID_TENANT_MODES.contains(&mode) => {
            let (line, col) = find_token_pos(content, mode);
            diagnostics.push(PlaygroundDiagnostic {
                code: "XSUAA003".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: format!(
                    "Invalid tenant-mode '{mode}'. Expected one of: dedicated, shared, external."
                ),
                file: file_name.to_owned(),
                line,
                column: col,
                end_line: None,
                end_column: None,
                quick_fix: Some(QuickFix {
                    title: "Change tenant-mode to 'dedicated'".to_owned(),
                    edits: vec![TextEdit {
                        file: file_name.to_owned(),
                        start_line: line,
                        start_col: col,
                        end_line: line,
                        end_col: col + mode.len(),
                        replacement: "dedicated".to_owned(),
                    }],
                }),
            });
        }
        _ => {}
    }

    // 3. Collect declared scopes
    let mut declared_scopes = BTreeSet::new();
    for scope in &doc.scopes {
        declared_scopes.insert(scope.name.clone());
        if !scope.name.starts_with("$XSAPPNAME.") {
            let (line, col) = find_token_pos(content, &scope.name);
            diagnostics.push(PlaygroundDiagnostic {
                code: "XSUAA005".to_owned(),
                severity: DiagnosticSeverity::Warning,
                message: format!(
                    "Scope '{}' should use the '$XSAPPNAME.' prefix for portable OAuth 2.0 service on SAP platform descriptors.",
                    scope.name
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

    // 4. Validate role-templates scope references
    let mut declared_templates = BTreeSet::new();
    for rt in &doc.role_templates {
        declared_templates.insert(rt.name.clone());
        for scope_ref in &rt.scope_references {
            let is_builtin = matches!(scope_ref.as_str(), "uaa.user" | "openid" | "uaa.resource");
            if !is_builtin && !declared_scopes.contains(scope_ref) {
                let (line, col) = find_token_pos(content, scope_ref);
                diagnostics.push(PlaygroundDiagnostic {
                    code: "XSUAA006".to_owned(),
                    severity: DiagnosticSeverity::Error,
                    message: format!(
                        "Role template '{}' references undefined scope '{scope_ref}'.",
                        rt.name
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
    }

    // 5. Validate role-collections template references
    for rc in &doc.role_collections {
        for tpl_ref in &rc.role_template_references {
            let short = tpl_ref
                .strip_prefix("$XSAPPNAME.")
                .unwrap_or(tpl_ref.as_str());
            if !declared_templates.contains(short) && !declared_templates.contains(tpl_ref) {
                let (line, col) = find_token_pos(content, tpl_ref);
                diagnostics.push(PlaygroundDiagnostic {
                    code: "XSUAA007".to_owned(),
                    severity: DiagnosticSeverity::Warning,
                    message: format!(
                        "Role collection '{}' references unknown role-template '{tpl_ref}'.",
                        rc.name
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
    }

    // 6. Validate oauth2-configuration redirect-uris
    if let Some(ref oauth) = doc.oauth2_configuration {
        for uri in &oauth.redirect_uris {
            if is_overly_broad_redirect_uri(uri) {
                let (line, col) = find_token_pos(content, uri);
                diagnostics.push(PlaygroundDiagnostic {
                    code: "XSUAA008".to_owned(),
                    severity: DiagnosticSeverity::Warning,
                    message: format!(
                        "Overly broad OAuth 2.0 redirect URI '{uri}'. Restrict redirect-uris to your specific subaccount host or trusted domain."
                    ),
                    file: file_name.to_owned(),
                    line,
                    column: col,
                    end_line: None,
                    end_column: None,
                    quick_fix: Some(QuickFix {
                        title: "Restrict redirect URI to sandbox Cloud Foundry host".to_owned(),
                        edits: vec![TextEdit {
                            file: file_name.to_owned(),
                            start_line: line,
                            start_col: col,
                            end_line: line,
                            end_col: col + uri.len(),
                            replacement: "https://*.cfapps.eu10.hana.ondemand.com/**".to_owned(),
                        }],
                    }),
                });
            }
        }
    }

    (Some(doc), diagnostics)
}

fn is_overly_broad_redirect_uri(uri: &str) -> bool {
    let trimmed = uri.trim();
    if trimmed == "*" || trimmed == "**" {
        return true;
    }
    if trimmed.starts_with("http://*")
        || trimmed.starts_with("https://*")
        || trimmed.starts_with("http://**")
        || trimmed.starts_with("https://**")
    {
        // Allow scoped SAP platform wildcard domains such as https://*.cfapps.eu10.hana.ondemand.com/**
        let after_scheme = trimmed
            .strip_prefix("https://")
            .or_else(|| trimmed.strip_prefix("http://"))
            .unwrap_or(trimmed);
        let host = after_scheme.split('/').next().unwrap_or("");
        // Broad if host is just "*", "**", or "*.com" / "*.net" / "*.org" (fewer than 3 dot-segments)
        let dot_count = host.matches('.').count();
        return host == "*" || host == "**" || dot_count < 2;
    }
    false
}

/// Mints a deterministic, clearly labeled simulated JWT for educational testing.
///
/// Built-in personas:
/// - `anonymous`: unauthenticated caller (no scopes, `anonymous: true`, empty token)
/// - `admin`: all scopes & role templates from `xs-security.json`
/// - `developer`: non-admin read/write scopes from `xs-security.json`
/// - `viewer`: read/view/display scopes from `xs-security.json`
/// - any other name: matched against `role-collections` or `role-templates` in `xs-security.json`
pub fn mint_simulated_jwt(
    xs_security: Option<&XsSecurityDoc>,
    persona: &str,
    user: Option<&str>,
    extra_roles: &[String],
    extra_scopes: &[String],
) -> SimulatedJwt {
    let persona_norm = persona.trim().to_ascii_lowercase();
    let xsappname = xs_security
        .and_then(|d| d.xsappname.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("sandbox-app")
        .to_owned();

    if persona_norm == "anonymous" || persona_norm == "anon" {
        return SimulatedJwt {
            token: String::new(),
            persona: "anonymous".to_owned(),
            user: "anonymous".to_owned(),
            xsappname,
            anonymous: true,
            scopes: Vec::new(),
            role_templates: Vec::new(),
            header: serde_json::json!({
                "alg": "HS256-SIM",
                "typ": "JWT",
                "simulated": true
            }),
            claims: serde_json::json!({
                "anonymous": true,
                "iss": "https://sandbox.authentication.sap.example/oauth/token",
                "scope": []
            }),
        };
    }

    let resolved_user = user
        .filter(|u| !u.trim().is_empty() && !u.eq_ignore_ascii_case("anonymous"))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{persona_norm}@sap.example"));

    let mut raw_scopes: BTreeSet<String> = BTreeSet::new();
    let mut role_templates: BTreeSet<String> = BTreeSet::new();

    if let Some(doc) = xs_security {
        match persona_norm.as_str() {
            "admin" => {
                for s in &doc.scopes {
                    raw_scopes.insert(s.name.clone());
                }
                for rt in &doc.role_templates {
                    role_templates.insert(rt.name.clone());
                    for sr in &rt.scope_references {
                        raw_scopes.insert(sr.clone());
                    }
                }
            }
            "viewer" => {
                for rt in &doc.role_templates {
                    let lower = rt.name.to_ascii_lowercase();
                    if lower.contains("view")
                        || lower.contains("read")
                        || lower.contains("display")
                        || lower.contains("user")
                    {
                        role_templates.insert(rt.name.clone());
                        for sr in &rt.scope_references {
                            raw_scopes.insert(sr.clone());
                        }
                    }
                }
                for s in &doc.scopes {
                    let lower = s.name.to_ascii_lowercase();
                    if lower.contains("read")
                        || lower.contains("view")
                        || lower.contains("display")
                        || lower.contains("get")
                    {
                        raw_scopes.insert(s.name.clone());
                    }
                }
            }
            "developer" => {
                for rt in &doc.role_templates {
                    let lower = rt.name.to_ascii_lowercase();
                    if !lower.contains("admin") {
                        role_templates.insert(rt.name.clone());
                        for sr in &rt.scope_references {
                            raw_scopes.insert(sr.clone());
                        }
                    }
                }
                for s in &doc.scopes {
                    let lower = s.name.to_ascii_lowercase();
                    if !lower.contains("admin") && !lower.contains("delete") {
                        raw_scopes.insert(s.name.clone());
                    }
                }
            }
            other => {
                // Match against role-collections or role-templates
                for rc in &doc.role_collections {
                    if rc.name.eq_ignore_ascii_case(other) {
                        for tpl_ref in &rc.role_template_references {
                            let short = tpl_ref.strip_prefix("$XSAPPNAME.").unwrap_or(tpl_ref);
                            if let Some(rt) = doc
                                .role_templates
                                .iter()
                                .find(|r| r.name.eq_ignore_ascii_case(short))
                            {
                                role_templates.insert(rt.name.clone());
                                for sr in &rt.scope_references {
                                    raw_scopes.insert(sr.clone());
                                }
                            }
                        }
                    }
                }
                for rt in &doc.role_templates {
                    if rt.name.eq_ignore_ascii_case(other) {
                        role_templates.insert(rt.name.clone());
                        for sr in &rt.scope_references {
                            raw_scopes.insert(sr.clone());
                        }
                    }
                }
            }
        }
    } else {
        // Fallback default scopes when no xs-security.json is present
        match persona_norm.as_str() {
            "admin" => {
                raw_scopes.insert("$XSAPPNAME.Admin".to_owned());
                raw_scopes.insert("$XSAPPNAME.Read".to_owned());
                raw_scopes.insert("$XSAPPNAME.Write".to_owned());
                role_templates.insert("Administrator".to_owned());
            }
            "viewer" => {
                raw_scopes.insert("$XSAPPNAME.Read".to_owned());
                role_templates.insert("Viewer".to_owned());
            }
            _ => {
                raw_scopes.insert("$XSAPPNAME.Read".to_owned());
                raw_scopes.insert("$XSAPPNAME.Write".to_owned());
                role_templates.insert("Developer".to_owned());
            }
        }
    }

    // Apply extra_roles (matching role templates if present, otherwise adding as scope/role)
    for role in extra_roles {
        let trimmed = role.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut matched_tpl = false;
        if let Some(doc) = xs_security {
            for rt in &doc.role_templates {
                if rt.name.eq_ignore_ascii_case(trimmed) {
                    matched_tpl = true;
                    role_templates.insert(rt.name.clone());
                    for sr in &rt.scope_references {
                        raw_scopes.insert(sr.clone());
                    }
                }
            }
        }
        if !matched_tpl {
            role_templates.insert(trimmed.to_owned());
            if trimmed.contains('.') {
                raw_scopes.insert(trimmed.to_owned());
            } else {
                raw_scopes.insert(format!("$XSAPPNAME.{trimmed}"));
            }
        }
    }

    for sc in extra_scopes {
        let trimmed = sc.trim();
        if !trimmed.is_empty() {
            raw_scopes.insert(trimmed.to_owned());
        }
    }

    raw_scopes.insert("openid".to_owned());
    raw_scopes.insert("uaa.user".to_owned());

    let resolved_scopes: Vec<String> = raw_scopes
        .into_iter()
        .map(|s| resolve_xsappname(&s, &xsappname))
        .collect();
    let role_templates_vec: Vec<String> = role_templates.into_iter().collect();

    let header = serde_json::json!({
        "alg": "HS256-SIM",
        "typ": "JWT",
        "kid": "simulated-sandbox-key-1"
    });

    let claims = serde_json::json!({
        "iss": "https://sandbox.authentication.sap.example/oauth/token",
        "sub": format!("sim-user-{}", resolved_user.replace('@', "-")),
        "user_name": resolved_user,
        "email": resolved_user,
        "origin": "sap.default",
        "zid": "dev-sandbox-eu10",
        "cid": format!("simulated-sandbox-client-{xsappname}"),
        "aud": [xsappname, "uaa"],
        "scope": resolved_scopes,
        "role_templates": role_templates_vec,
        "persona": persona_norm,
        "iat": 1798761600u64,
        "exp": 1798804800u64,
        "simulated": true
    });

    let header_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_string(&header).unwrap_or_default());
    let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_string(&claims).unwrap_or_default());
    let sig_input = format!("simulated-sandbox-sig:{header_b64}.{payload_b64}");
    let sig_b64 = URL_SAFE_NO_PAD.encode(deterministic_fnv_hex(&sig_input));
    let token = format!("{header_b64}.{payload_b64}.{sig_b64}");

    SimulatedJwt {
        token,
        persona: persona_norm,
        user: resolved_user,
        xsappname,
        anonymous: false,
        scopes: resolved_scopes,
        role_templates: role_templates_vec,
        header,
        claims,
    }
}

pub fn resolve_xsappname(scope: &str, xsappname: &str) -> String {
    if let Some(rest) = scope.strip_prefix("$XSAPPNAME.") {
        format!("{xsappname}.{rest}")
    } else {
        scope.to_owned()
    }
}

fn deterministic_fnv_hex(input: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("simsig-{hash:016x}")
}

fn find_token_pos(content: &str, needle: &str) -> (usize, usize) {
    for (idx, line) in content.lines().enumerate() {
        if let Some(pos) = line.find(needle) {
            return (idx + 1, pos + 1);
        }
    }
    (1, 1)
}
