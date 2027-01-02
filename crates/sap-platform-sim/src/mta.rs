//! `mta.yaml` Multi-Target Application parser, linter, dependency graph builder,
//! and simulated Cloud Foundry runtime on SAP platform deployment engine.

use crate::topology::{
    CfApp, CfRoute, CfServiceBinding, CfServiceInstance, PlatformTopology, service_display_name,
};
use sap_playground_core::diagnostics::ConsoleBuffer;
use sap_playground_core::{
    ConsoleLevel, DiagnosticSeverity, PlaygroundDiagnostic, QuickFix, TextEdit,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MtaProvides {
    pub name: String,
    #[serde(default)]
    pub properties: BTreeMap<String, serde_yaml::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MtaRequires {
    pub name: String,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub properties: BTreeMap<String, serde_yaml::Value>,
    #[serde(default)]
    pub parameters: BTreeMap<String, serde_yaml::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MtaModule {
    pub name: String,
    #[serde(rename = "type")]
    pub module_type: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub requires: Vec<MtaRequires>,
    #[serde(default)]
    pub provides: Vec<MtaProvides>,
    #[serde(default)]
    pub parameters: BTreeMap<String, serde_yaml::Value>,
    #[serde(default, rename = "build-parameters")]
    pub build_parameters: Option<serde_yaml::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MtaResource {
    pub name: String,
    #[serde(rename = "type")]
    pub resource_type: String,
    #[serde(default)]
    pub parameters: BTreeMap<String, serde_yaml::Value>,
    #[serde(default)]
    pub properties: BTreeMap<String, serde_yaml::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MtaDocument {
    #[serde(default, rename = "_schema-version")]
    pub schema_version: Option<String>,
    #[serde(default, rename = "ID")]
    pub id: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub modules: Vec<MtaModule>,
    #[serde(default)]
    pub resources: Vec<MtaResource>,
    #[serde(default)]
    pub parameters: BTreeMap<String, serde_yaml::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MtaGraphNode {
    pub id: String,
    pub label: String,
    pub kind: String,
    pub node_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_plan: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MtaGraphEdge {
    pub from: String,
    pub to: String,
    pub relation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via_provides: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MtaGraph {
    pub id: String,
    pub version: String,
    pub schema_version: String,
    #[serde(default)]
    pub nodes: Vec<MtaGraphNode>,
    #[serde(default)]
    pub edges: Vec<MtaGraphEdge>,
    #[serde(default)]
    pub deploy_order: Vec<String>,
    pub has_cycle: bool,
    #[serde(default)]
    pub diagnostics: Vec<PlaygroundDiagnostic>,
}

/// Parses, lints, and constructs a dependency graph + topological deploy order for `mta.yaml`.
pub fn parse_and_analyze_mta(file_name: &str, content: &str) -> (Option<MtaDocument>, MtaGraph) {
    let mut diagnostics = Vec::new();
    let doc: MtaDocument = match serde_yaml::from_str(content) {
        Ok(d) => d,
        Err(err) => {
            let (line, col) = err
                .location()
                .map(|loc| (loc.line().max(1), loc.column().max(1)))
                .unwrap_or((1, 1));
            diagnostics.push(PlaygroundDiagnostic {
                code: "MTA001".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: format!("Invalid mta.yaml YAML syntax: {err}"),
                file: file_name.to_owned(),
                line,
                column: col,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
            return (
                None,
                MtaGraph {
                    diagnostics,
                    ..MtaGraph::default()
                },
            );
        }
    };

    // Required top-level metadata checks
    if doc
        .schema_version
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        diagnostics.push(PlaygroundDiagnostic {
            code: "MTA002".to_owned(),
            severity: DiagnosticSeverity::Warning,
            message: "Missing '_schema-version' in mta.yaml (recommended: '3.3.0').".to_owned(),
            file: file_name.to_owned(),
            line: 1,
            column: 1,
            end_line: None,
            end_column: None,
            quick_fix: Some(QuickFix {
                title: "Add '_schema-version: \"3.3.0\"'".to_owned(),
                edits: vec![TextEdit {
                    file: file_name.to_owned(),
                    start_line: 1,
                    start_col: 1,
                    end_line: 1,
                    end_col: 1,
                    replacement: "_schema-version: \"3.3.0\"\n".to_owned(),
                }],
            }),
        });
    }

    if doc.id.as_deref().map(str::trim).unwrap_or("").is_empty() {
        diagnostics.push(PlaygroundDiagnostic {
            code: "MTA003".to_owned(),
            severity: DiagnosticSeverity::Error,
            message: "Missing required 'ID' field in mta.yaml.".to_owned(),
            file: file_name.to_owned(),
            line: 1,
            column: 1,
            end_line: None,
            end_column: None,
            quick_fix: None,
        });
    }

    if doc
        .version
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        diagnostics.push(PlaygroundDiagnostic {
            code: "MTA004".to_owned(),
            severity: DiagnosticSeverity::Error,
            message: "Missing required 'version' field in mta.yaml.".to_owned(),
            file: file_name.to_owned(),
            line: 1,
            column: 1,
            end_line: None,
            end_column: None,
            quick_fix: None,
        });
    }

    // Index resources and module provides
    let mut resource_names = BTreeSet::new();
    let mut provides_owner: BTreeMap<String, String> = BTreeMap::new();
    let mut module_names = BTreeSet::new();
    let mut nodes = Vec::new();

    for res in &doc.resources {
        if !resource_names.insert(res.name.clone()) {
            let (line, col) = find_token_pos(content, &res.name);
            diagnostics.push(PlaygroundDiagnostic {
                code: "MTA005".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: format!("Duplicate resource name '{}' in mta.yaml.", res.name),
                file: file_name.to_owned(),
                line,
                column: col,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
        }
        let service = yaml_str(&res.parameters, "service");
        let service_plan = yaml_str(&res.parameters, "service-plan");
        nodes.push(MtaGraphNode {
            id: res.name.clone(),
            label: res.name.clone(),
            kind: "resource".to_owned(),
            node_type: res.resource_type.clone(),
            path: None,
            service,
            service_plan,
        });
    }

    for module in &doc.modules {
        if !module_names.insert(module.name.clone()) {
            let (line, col) = find_token_pos(content, &module.name);
            diagnostics.push(PlaygroundDiagnostic {
                code: "MTA005".to_owned(),
                severity: DiagnosticSeverity::Error,
                message: format!("Duplicate module name '{}' in mta.yaml.", module.name),
                file: file_name.to_owned(),
                line,
                column: col,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
        }
        for prov in &module.provides {
            provides_owner.insert(prov.name.clone(), module.name.clone());
        }
        nodes.push(MtaGraphNode {
            id: module.name.clone(),
            label: module.name.clone(),
            kind: "module".to_owned(),
            node_type: module.module_type.clone(),
            path: module.path.clone(),
            service: None,
            service_plan: None,
        });

        // Lint missing build-parameters on code modules
        let is_code_module = matches!(
            module.module_type.to_ascii_lowercase().as_str(),
            "nodejs" | "java" | "python" | "html5" | "approuter.nodejs"
        );
        if is_code_module && module.build_parameters.is_none() {
            let (line, col) = find_token_pos(content, &module.name);
            diagnostics.push(PlaygroundDiagnostic {
                code: "MTA007".to_owned(),
                severity: DiagnosticSeverity::Warning,
                message: format!(
                    "Module '{}' (type '{}') is missing 'build-parameters'. Declare build-parameters for deterministic mbt builds.",
                    module.name, module.module_type
                ),
                file: file_name.to_owned(),
                line,
                column: col,
                end_line: None,
                end_column: None,
                quick_fix: None,
            });
        }

        // Lint deprecated buildpacks
        if let Some(bp) = yaml_str(&module.parameters, "buildpack")
            && let Some((reason, replacement)) = check_deprecated_buildpack(&bp)
        {
            let (line, col) = find_token_pos(content, &bp);
            let quick_fix = replacement.map(|repl| QuickFix {
                title: format!("Replace deprecated buildpack with '{repl}'"),
                edits: vec![TextEdit {
                    file: file_name.to_owned(),
                    start_line: line,
                    start_col: col,
                    end_line: line,
                    end_col: col + bp.len(),
                    replacement: repl.to_owned(),
                }],
            });
            diagnostics.push(PlaygroundDiagnostic {
                code: "MTA008".to_owned(),
                severity: DiagnosticSeverity::Warning,
                message: format!(
                    "Module '{}' uses deprecated buildpack '{bp}': {reason}",
                    module.name
                ),
                file: file_name.to_owned(),
                line,
                column: col,
                end_line: None,
                end_column: None,
                quick_fix,
            });
        }
    }

    // Build edges and validate requires references
    let mut edges = Vec::new();
    // Dependency adjacency: dep -> dependents (for Kahn's topological sort)
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();

    for res in &doc.resources {
        in_degree.entry(res.name.clone()).or_insert(0);
        dependents.entry(res.name.clone()).or_default();
    }
    for module in &doc.modules {
        in_degree.entry(module.name.clone()).or_insert(0);
        dependents.entry(module.name.clone()).or_default();
    }

    for module in &doc.modules {
        for req in &module.requires {
            if resource_names.contains(&req.name) {
                edges.push(MtaGraphEdge {
                    from: module.name.clone(),
                    to: req.name.clone(),
                    relation: "requires-resource".to_owned(),
                    via_provides: None,
                });
                let list = dependents.entry(req.name.clone()).or_default();
                if !list.contains(&module.name) {
                    list.push(module.name.clone());
                    *in_degree.entry(module.name.clone()).or_insert(0) += 1;
                }
            } else if let Some(provider_module) = provides_owner.get(&req.name) {
                edges.push(MtaGraphEdge {
                    from: module.name.clone(),
                    to: provider_module.clone(),
                    relation: "requires-module".to_owned(),
                    via_provides: Some(req.name.clone()),
                });
                if provider_module == &module.name {
                    let (line, col) = find_token_pos(content, &req.name);
                    diagnostics.push(PlaygroundDiagnostic {
                        code: "MTA009".to_owned(),
                        severity: DiagnosticSeverity::Error,
                        message: format!(
                            "Circular module dependency: module '{}' requires its own provides '{}'.",
                            module.name, req.name
                        ),
                        file: file_name.to_owned(),
                        line,
                        column: col,
                        end_line: None,
                        end_column: None,
                        quick_fix: None,
                    });
                }
                let list = dependents.entry(provider_module.clone()).or_default();
                if !list.contains(&module.name) {
                    list.push(module.name.clone());
                    *in_degree.entry(module.name.clone()).or_insert(0) += 1;
                }
            } else {
                let (line, col) = find_token_pos(content, &req.name);
                diagnostics.push(PlaygroundDiagnostic {
                    code: "MTA006".to_owned(),
                    severity: DiagnosticSeverity::Error,
                    message: format!(
                        "Module '{}' requires '{}', which does not match any declared resource or module 'provides' entry.",
                        module.name, req.name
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

    // Kahn's topological sort (resources first, then modules with in_degree == 0)
    let mut queue = VecDeque::new();
    for res in &doc.resources {
        if in_degree.get(&res.name).copied().unwrap_or(0) == 0 {
            queue.push_back(res.name.clone());
        }
    }
    for module in &doc.modules {
        if in_degree.get(&module.name).copied().unwrap_or(0) == 0 && !queue.contains(&module.name) {
            queue.push_back(module.name.clone());
        }
    }

    let mut deploy_order = Vec::new();
    while let Some(node) = queue.pop_front() {
        deploy_order.push(node.clone());
        if let Some(next_nodes) = dependents.get(&node) {
            for next in next_nodes {
                if let Some(deg) = in_degree.get_mut(next) {
                    *deg = deg.saturating_sub(1);
                    if *deg == 0 {
                        queue.push_back(next.clone());
                    }
                }
            }
        }
    }

    let total_unique = in_degree.len();
    let has_cycle = deploy_order.len() < total_unique;
    if has_cycle {
        let cycle_nodes: Vec<String> = in_degree
            .iter()
            .filter(|(_, deg)| **deg > 0)
            .map(|(name, _)| name.clone())
            .collect();
        let first_name = cycle_nodes.first().map(String::as_str).unwrap_or("");
        let (line, col) = find_token_pos(content, first_name);
        diagnostics.push(PlaygroundDiagnostic {
            code: "MTA009".to_owned(),
            severity: DiagnosticSeverity::Error,
            message: format!(
                "Circular module dependency detected involving: {}. Break the cycle so Cloud Foundry runtime on SAP platform can compute a valid deployment order.",
                cycle_nodes.join(" -> ")
            ),
            file: file_name.to_owned(),
            line,
            column: col,
            end_line: None,
            end_column: None,
            quick_fix: None,
        });
    }

    let graph = MtaGraph {
        id: doc.id.clone().unwrap_or_else(|| "unnamed-mta".to_owned()),
        version: doc.version.clone().unwrap_or_else(|| "0.0.1".to_owned()),
        schema_version: doc
            .schema_version
            .clone()
            .unwrap_or_else(|| "3.3.0".to_owned()),
        nodes,
        edges,
        deploy_order,
        has_cycle,
        diagnostics,
    };

    (Some(doc), graph)
}

/// Simulates `cf deploy` for a parsed `MtaDocument`, mutating `PlatformTopology`
/// (creating service instances, apps, routes, bindings, AuditLog, and Event Mesh events).
pub fn simulate_mta_deploy(
    topology: &mut PlatformTopology,
    doc: &MtaDocument,
    console: &mut ConsoleBuffer,
) {
    let mta_id = doc.id.as_deref().unwrap_or("unnamed-mta");
    let version = doc.version.as_deref().unwrap_or("0.0.1");
    let actor = topology.target.user.clone();
    let region = topology
        .active_subaccount()
        .map(|s| s.region.clone())
        .unwrap_or_else(|| "eu10".to_owned());
    let subdomain = topology
        .active_subaccount()
        .map(|s| s.subdomain.clone())
        .unwrap_or_else(|| "dev-sandbox-eu10".to_owned());

    console.push(
        ConsoleLevel::Info,
        format!(
            "Deploying Multi-Target Application '{mta_id}' v{version} to Cloud Foundry runtime on SAP platform (org: {}, space: {})...",
            topology.target.cf_org, topology.target.cf_space
        ),
    );

    // Build provides map for module-to-module wiring
    let mut provides_owner: BTreeMap<String, String> = BTreeMap::new();
    for m in &doc.modules {
        for p in &m.provides {
            provides_owner.insert(p.name.clone(), m.name.clone());
        }
    }

    // 1. Provision managed resources as CF service instances
    let mut resource_names = BTreeSet::new();
    for res in &doc.resources {
        resource_names.insert(res.name.clone());
        let service = yaml_str(&res.parameters, "service")
            .unwrap_or_else(|| infer_service_from_type(&res.resource_type));
        let plan = yaml_str(&res.parameters, "service-plan").unwrap_or_else(|| "lite".to_owned());
        let instance_name =
            yaml_str(&res.parameters, "service-name").unwrap_or_else(|| res.name.clone());
        let params_json =
            serde_json::to_value(&res.parameters).unwrap_or_else(|_| serde_json::json!({}));

        if let Some(space) = topology.active_space_mut() {
            if let Some(existing) = space
                .service_instances
                .iter_mut()
                .find(|s| s.name == instance_name)
            {
                existing.service = service.clone();
                existing.display_name = service_display_name(&service);
                existing.plan = plan.clone();
                existing.status = "update succeeded".to_owned();
                existing.parameters = params_json;
                console.push(
                    ConsoleLevel::Info,
                    format!(
                        "  [service] Updated '{}' ({} / {plan})",
                        existing.name, existing.display_name
                    ),
                );
            } else {
                let display = service_display_name(&service);
                space.service_instances.push(CfServiceInstance {
                    name: instance_name.clone(),
                    service: service.clone(),
                    display_name: display.clone(),
                    plan: plan.clone(),
                    status: "create succeeded".to_owned(),
                    bound_apps: Vec::new(),
                    parameters: params_json,
                    tags: vec![service.clone()],
                    mapped_org: None,
                    mapped_space: None,
                });
                console.push(
                    ConsoleLevel::Info,
                    format!("  [service] Created '{instance_name}' ({display} / {plan})"),
                );
            }
        }
    }

    // 2. Deploy modules as CF apps and bind required services
    for module in &doc.modules {
        let memory_mb = yaml_str(&module.parameters, "memory")
            .and_then(|s| parse_memory_mb(&s))
            .unwrap_or(256);
        let instances = module
            .parameters
            .get("instances")
            .and_then(|v| v.as_u64())
            .map(|n| n as u32)
            .unwrap_or(1);
        let buildpack = yaml_str(&module.parameters, "buildpack")
            .unwrap_or_else(|| infer_buildpack(&module.module_type));
        let host = format!("{subdomain}-{}", module.name);
        let domain = format!("cfapps.{region}.hana.ondemand.com");
        let route_url = format!("{host}.{domain}");

        let mut bound_services = Vec::new();
        let mut env = BTreeMap::new();
        let mut destinations_env = Vec::new();

        for req in &module.requires {
            if resource_names.contains(&req.name) {
                let svc_name = doc
                    .resources
                    .iter()
                    .find(|r| r.name == req.name)
                    .and_then(|r| yaml_str(&r.parameters, "service-name"))
                    .unwrap_or_else(|| req.name.clone());
                if !bound_services.contains(&svc_name) {
                    bound_services.push(svc_name);
                }
            } else if let Some(provider_mod) = provides_owner.get(&req.name) {
                let provider_url = format!("https://{subdomain}-{provider_mod}.{domain}");
                if req.group.as_deref() == Some("destinations") {
                    let dest_name =
                        yaml_str(&req.properties, "name").unwrap_or_else(|| req.name.clone());
                    destinations_env.push(serde_json::json!({
                        "name": dest_name,
                        "url": provider_url,
                        "forwardAuthToken": true
                    }));
                } else {
                    env.insert(
                        format!(
                            "MTA_PROVIDES_{}",
                            req.name.to_ascii_uppercase().replace('-', "_")
                        ),
                        provider_url,
                    );
                }
            }
        }

        if !destinations_env.is_empty() {
            env.insert(
                "destinations".to_owned(),
                serde_json::to_string(&destinations_env).unwrap_or_else(|_| "[]".to_owned()),
            );
        }

        if let Some(space) = topology.active_space_mut() {
            let log_line = format!(
                "2027-01-01T00:01:00Z [APP/PROC/WEB/0] OUT Deployed '{}' from MTA '{mta_id}' v{version}",
                module.name
            );
            if let Some(existing) = space.apps.iter_mut().find(|a| a.name == module.name) {
                existing.state = "STARTED".to_owned();
                existing.instances = instances;
                existing.memory_mb = memory_mb;
                existing.buildpack = buildpack.clone();
                if !existing.routes.contains(&route_url) {
                    existing.routes.push(route_url.clone());
                }
                for svc in &bound_services {
                    if !existing.bound_services.contains(svc) {
                        existing.bound_services.push(svc.clone());
                    }
                }
                existing.env.extend(env);
                existing.logs.push(log_line);
            } else {
                space.apps.push(CfApp {
                    name: module.name.clone(),
                    state: "STARTED".to_owned(),
                    instances,
                    memory_mb,
                    disk_mb: 1024,
                    buildpack: buildpack.clone(),
                    routes: vec![route_url.clone()],
                    bound_services: bound_services.clone(),
                    env,
                    logs: vec![log_line],
                });
            }

            if !space
                .routes
                .iter()
                .any(|r| r.host == host && r.domain == domain)
            {
                space.routes.push(CfRoute {
                    host,
                    domain,
                    path: None,
                    apps: vec![module.name.clone()],
                });
            }

            for svc in &bound_services {
                if !space
                    .service_bindings
                    .iter()
                    .any(|b| b.app_name == module.name && b.service_instance == *svc)
                {
                    space.service_bindings.push(CfServiceBinding {
                        app_name: module.name.clone(),
                        service_instance: svc.clone(),
                        binding_name: format!("{}-{svc}", module.name),
                    });
                }
                if let Some(inst) = space.service_instances.iter_mut().find(|s| s.name == *svc)
                    && !inst.bound_apps.contains(&module.name)
                {
                    inst.bound_apps.push(module.name.clone());
                }
            }
        }

        console.push(
            ConsoleLevel::Info,
            format!(
                "  [module] Started '{}' ({buildpack}, {memory_mb}M, route: https://{route_url}, bindings: {:?})",
                module.name, bound_services
            ),
        );
    }

    topology.record_audit(
        actor,
        "mta.deploy",
        mta_id,
        "SUCCESS",
        format!(
            "Deployed MTA '{mta_id}' v{version} ({} modules, {} resources)",
            doc.modules.len(),
            doc.resources.len()
        ),
    );
    topology.publish_event(
        "sap/platform/mta/deployed/v1",
        "sap/platform/v1",
        format!(
            "MTA {mta_id} v{version} deployed to space {}",
            topology.target.cf_space
        ),
    );

    console.push(
        ConsoleLevel::Info,
        format!("Process finished. MTA '{mta_id}' v{version} is live on Cloud Foundry runtime on SAP platform."),
    );
}

fn yaml_str(map: &BTreeMap<String, serde_yaml::Value>, key: &str) -> Option<String> {
    map.get(key).and_then(|v| v.as_str()).map(str::to_owned)
}

fn infer_service_from_type(resource_type: &str) -> String {
    let lower = resource_type.to_ascii_lowercase();
    if lower.contains("xsuaa") {
        "xsuaa".to_owned()
    } else if lower.contains("hana") || lower.contains("hdi") {
        "hana".to_owned()
    } else if lower.contains("destination") {
        "destination".to_owned()
    } else if lower.contains("postgres") {
        "postgresql-db".to_owned()
    } else {
        "managed-service".to_owned()
    }
}

fn infer_buildpack(module_type: &str) -> String {
    match module_type.to_ascii_lowercase().as_str() {
        "nodejs" | "approuter.nodejs" => "nodejs_buildpack".to_owned(),
        "java" => "sap_java_buildpack_jakarta".to_owned(),
        "python" => "python_buildpack".to_owned(),
        "html5" => "staticfile_buildpack".to_owned(),
        _ => "nodejs_buildpack".to_owned(),
    }
}

fn parse_memory_mb(raw: &str) -> Option<u32> {
    let upper = raw.trim().to_ascii_uppercase();
    if let Some(num) = upper.strip_suffix("GB").or_else(|| upper.strip_suffix('G')) {
        num.trim().parse::<u32>().ok().map(|g| g * 1024)
    } else if let Some(num) = upper.strip_suffix("MB").or_else(|| upper.strip_suffix('M')) {
        num.trim().parse::<u32>().ok()
    } else {
        upper.parse::<u32>().ok()
    }
}

fn check_deprecated_buildpack(bp: &str) -> Option<(&'static str, Option<&'static str>)> {
    let trimmed = bp.trim();
    if trimmed == "sap_java_buildpack" {
        return Some((
            "SAP Java Buildpack 1 is deprecated; migrate to SAP Java Buildpack 2 (Jakarta EE).",
            Some("sap_java_buildpack_jakarta"),
        ));
    }
    if trimmed.starts_with("https://github.com/cloudfoundry/")
        || trimmed.starts_with("http://github.com/cloudfoundry/")
    {
        return Some((
            "Direct GitHub buildpack URLs are deprecated in Cloud Foundry runtime on SAP platform; use system-managed buildpack names.",
            Some("nodejs_buildpack"),
        ));
    }
    if matches!(trimmed, "ruby_buildpack" | "php_buildpack") {
        return Some((
            "Legacy buildpack is deprecated on SAP Business AI Platform; use nodejs_buildpack, python_buildpack, or sap_java_buildpack_jakarta.",
            None,
        ));
    }
    None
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
