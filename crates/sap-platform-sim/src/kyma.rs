//! `kubectl` CLI emulator for **Kyma runtime on SAP platform** (pure Rust, zero OS/FS deps, WASM-ready).
//!
//! Supports `get`, `apply -f` (including multi-document `---` YAML manifests),
//! `describe`, `logs`, and `delete` against `PlatformTopology::kyma_namespaces`.

use crate::topology::{
    KymaApiRule, KymaDeployment, KymaNamespace, KymaService, KymaServiceBinding, PlatformTopology,
};
use sap_playground_core::WorkspaceFile;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Executes a `kubectl` command against the active subaccount's **Kyma runtime on SAP platform**.
/// Returns `(exit_code, output_lines, is_json)`.
pub fn exec_kubectl_cli(
    args: &[String],
    files: &[WorkspaceFile],
    topology: &mut PlatformTopology,
) -> (i32, Vec<String>, bool) {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" || args[0] == "help" {
        return (
            0,
            vec![
                "kubectl (Kyma runtime on SAP platform — Educational Sandbox)".to_owned(),
                "Supported commands:".to_owned(),
                "  kubectl get namespaces|pods|deployments|services|apirules|servicebindings [-n <ns>] [-A] [-o json]".to_owned(),
                "  kubectl get deployments,apirules -o json".to_owned(),
                "  kubectl apply -f <workspace-file.yaml> [-n <ns>]".to_owned(),
                "  kubectl describe <kind> <name> [-n <ns>]".to_owned(),
                "  kubectl logs <deployment|pod> [-n <ns>]".to_owned(),
                "  kubectl delete <kind> <name> [-n <ns>]".to_owned(),
            ],
            false,
        );
    }

    match args[0].as_str() {
        "get" => exec_get(&args[1..], topology),
        "apply" => exec_apply(&args[1..], files, topology),
        "describe" => exec_describe(&args[1..], topology),
        "logs" => exec_logs(&args[1..], topology),
        "delete" => exec_delete(&args[1..], files, topology),
        other => (
            1,
            vec![format!(
                "Unsupported 'kubectl' subcommand '{other}'. Supported: get, apply, describe, logs, delete."
            )],
            false,
        ),
    }
}

fn flag_val<'a>(args: &'a [String], names: &[&str]) -> Option<&'a str> {
    for (idx, arg) in args.iter().enumerate() {
        for name in names {
            if arg == name {
                return args.get(idx + 1).map(String::as_str);
            }
            if let Some(rest) = arg.strip_prefix(&format!("{name}=")) {
                return Some(rest);
            }
        }
    }
    None
}

fn positional<'a>(args: &'a [String], value_flags: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut skip = false;
    for a in args {
        if skip {
            skip = false;
            continue;
        }
        if value_flags.iter().any(|f| a == f) {
            skip = true;
            continue;
        }
        if a.starts_with('-') {
            continue;
        }
        out.push(a.as_str());
    }
    out
}

fn normalize_kind(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ns" | "namespace" | "namespaces" => Some("namespaces"),
        "po" | "pod" | "pods" => Some("pods"),
        "deploy" | "deployment" | "deployments" => Some("deployments"),
        "svc" | "service" | "services" => Some("services"),
        "apirule" | "apirules" | "apirules.gateway.kyma-project.io" => Some("apirules"),
        "sb" | "servicebinding" | "servicebindings" | "servicebindings.services.cloud.sap.com" => {
            Some("servicebindings")
        }
        "all" => Some("all"),
        _ => None,
    }
}

fn pod_name(deploy_name: &str, idx: u32) -> String {
    format!("{deploy_name}-7d9f8c6b5-{idx}")
}

fn ensure_namespace<'a>(
    namespaces: &'a mut Vec<KymaNamespace>,
    ns_name: &str,
) -> &'a mut KymaNamespace {
    if let Some(pos) = namespaces.iter().position(|n| n.name == ns_name) {
        return &mut namespaces[pos];
    }
    namespaces.push(KymaNamespace {
        name: ns_name.to_owned(),
        deployments: Vec::new(),
        services: Vec::new(),
        api_rules: Vec::new(),
        service_bindings: Vec::new(),
    });
    namespaces.last_mut().expect("just pushed")
}

fn exec_get(args: &[String], topology: &PlatformTopology) -> (i32, Vec<String>, bool) {
    let output_fmt = flag_val(args, &["-o", "--output"]).unwrap_or("table");
    let all_ns = args.iter().any(|a| a == "-A" || a == "--all-namespaces");
    let ns_filter = flag_val(args, &["-n", "--namespace"]).unwrap_or("default");
    let pos = positional(
        args,
        &["-n", "--namespace", "-o", "--output", "-l", "--selector"],
    );

    let Some(&raw_kinds) = pos.first() else {
        return (
            1,
            vec!["Usage: kubectl get <namespaces|pods|deployments|services|apirules|servicebindings> [-n <ns>] [-o json]".to_owned()],
            false,
        );
    };
    let name_filter = pos.get(1).copied();

    let mut kinds: Vec<&'static str> = Vec::new();
    for part in raw_kinds.split(',') {
        match normalize_kind(part) {
            Some("all") => {
                for k in [
                    "pods",
                    "deployments",
                    "services",
                    "apirules",
                    "servicebindings",
                ] {
                    if !kinds.contains(&k) {
                        kinds.push(k);
                    }
                }
            }
            Some(k) => {
                if !kinds.contains(&k) {
                    kinds.push(k);
                }
            }
            None => {
                return (
                    1,
                    vec![format!(
                        "Error from Kyma runtime on SAP platform: unknown resource kind '{part}'."
                    )],
                    false,
                );
            }
        }
    }

    let Some(sub) = topology.active_subaccount() else {
        return (1, vec!["No active subaccount found.".to_owned()], false);
    };

    let target_namespaces: Vec<&KymaNamespace> = if all_ns || kinds.contains(&"namespaces") {
        sub.kyma_namespaces.iter().collect()
    } else {
        sub.kyma_namespaces
            .iter()
            .filter(|n| n.name == ns_filter)
            .collect()
    };

    if output_fmt.eq_ignore_ascii_case("json") {
        let mut items: Vec<Value> = Vec::new();
        for kind in &kinds {
            collect_json_items(kind, &target_namespaces, name_filter, &mut items);
        }
        let doc = json!({
            "apiVersion": "v1",
            "kind": "List",
            "items": items
        });
        let pretty = serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_owned());
        return (0, pretty.lines().map(str::to_owned).collect(), true);
    }

    let mut lines = Vec::new();
    for (k_idx, kind) in kinds.iter().enumerate() {
        if k_idx > 0 && !lines.is_empty() {
            lines.push(String::new());
        }
        match *kind {
            "namespaces" => {
                lines.push(format!("{:<22} {:<10} {}", "NAME", "STATUS", "DEPLOYMENTS"));
                for ns in &sub.kyma_namespaces {
                    if name_filter.is_some_and(|f| f != ns.name) {
                        continue;
                    }
                    lines.push(format!(
                        "{:<22} {:<10} {}",
                        ns.name,
                        "Active",
                        ns.deployments.len()
                    ));
                }
            }
            "deployments" => {
                lines.push(format!(
                    "{:<14} {:<24} {:<10} {:<10} {}",
                    "NAMESPACE", "NAME", "READY", "STATUS", "IMAGE"
                ));
                for ns in &target_namespaces {
                    for d in &ns.deployments {
                        if name_filter.is_some_and(|f| f != d.name) {
                            continue;
                        }
                        lines.push(format!(
                            "{:<14} {:<24} {:<10} {:<10} {}",
                            ns.name,
                            d.name,
                            format!("{}/{}", d.ready_replicas, d.replicas),
                            d.status,
                            d.image
                        ));
                    }
                }
            }
            "pods" => {
                lines.push(format!(
                    "{:<14} {:<34} {:<8} {:<10} {}",
                    "NAMESPACE", "NAME", "READY", "STATUS", "RESTARTS"
                ));
                for ns in &target_namespaces {
                    for d in &ns.deployments {
                        for i in 0..d.replicas.max(1) {
                            let pname = pod_name(&d.name, i);
                            if name_filter.is_some_and(|f| f != pname && f != d.name) {
                                continue;
                            }
                            let ready = if i < d.ready_replicas { "1/1" } else { "0/1" };
                            lines.push(format!(
                                "{:<14} {:<34} {:<8} {:<10} {}",
                                ns.name, pname, ready, d.status, 0
                            ));
                        }
                    }
                }
            }
            "services" => {
                lines.push(format!(
                    "{:<14} {:<24} {:<12} {:<14} {}",
                    "NAMESPACE", "NAME", "TYPE", "CLUSTER-IP", "PORT(S)"
                ));
                for ns in &target_namespaces {
                    for s in &ns.services {
                        if name_filter.is_some_and(|f| f != s.name) {
                            continue;
                        }
                        lines.push(format!(
                            "{:<14} {:<24} {:<12} {:<14} {}/TCP",
                            ns.name, s.name, s.service_type, s.cluster_ip, s.port
                        ));
                    }
                }
            }
            "apirules" => {
                lines.push(format!(
                    "{:<14} {:<24} {:<40} {:<10} {}",
                    "NAMESPACE", "NAME", "HOST", "ACCESS", "STATUS"
                ));
                for ns in &target_namespaces {
                    for r in &ns.api_rules {
                        if name_filter.is_some_and(|f| f != r.name) {
                            continue;
                        }
                        lines.push(format!(
                            "{:<14} {:<24} {:<40} {:<10} {}",
                            ns.name, r.name, r.host, r.access_strategy, r.status
                        ));
                    }
                }
            }
            "servicebindings" => {
                lines.push(format!(
                    "{:<14} {:<24} {:<24} {}",
                    "NAMESPACE", "NAME", "INSTANCE", "SECRET"
                ));
                for ns in &target_namespaces {
                    for b in &ns.service_bindings {
                        if name_filter.is_some_and(|f| f != b.name) {
                            continue;
                        }
                        lines.push(format!(
                            "{:<14} {:<24} {:<24} {}",
                            ns.name, b.name, b.service_instance, b.secret_name
                        ));
                    }
                }
            }
            _ => {}
        }
    }

    (0, lines, false)
}

fn collect_json_items(
    kind: &str,
    namespaces: &[&KymaNamespace],
    name_filter: Option<&str>,
    items: &mut Vec<Value>,
) {
    match kind {
        "namespaces" => {
            for ns in namespaces {
                if name_filter.is_some_and(|f| f != ns.name) {
                    continue;
                }
                items.push(json!({
                    "apiVersion": "v1",
                    "kind": "Namespace",
                    "metadata": { "name": ns.name },
                    "status": { "phase": "Active" }
                }));
            }
        }
        "deployments" => {
            for ns in namespaces {
                for d in &ns.deployments {
                    if name_filter.is_some_and(|f| f != d.name) {
                        continue;
                    }
                    items.push(json!({
                        "apiVersion": "apps/v1",
                        "kind": "Deployment",
                        "metadata": { "name": d.name, "namespace": ns.name },
                        "spec": {
                            "replicas": d.replicas,
                            "template": {
                                "spec": {
                                    "containers": [{ "name": d.name, "image": d.image }]
                                }
                            }
                        },
                        "status": {
                            "replicas": d.replicas,
                            "readyReplicas": d.ready_replicas,
                            "phase": d.status
                        }
                    }));
                }
            }
        }
        "pods" => {
            for ns in namespaces {
                for d in &ns.deployments {
                    for i in 0..d.replicas.max(1) {
                        let pname = pod_name(&d.name, i);
                        if name_filter.is_some_and(|f| f != pname && f != d.name) {
                            continue;
                        }
                        items.push(json!({
                            "apiVersion": "v1",
                            "kind": "Pod",
                            "metadata": {
                                "name": pname,
                                "namespace": ns.name,
                                "labels": { "app": d.name }
                            },
                            "spec": {
                                "containers": [{ "name": d.name, "image": d.image }]
                            },
                            "status": {
                                "phase": d.status,
                                "ready": i < d.ready_replicas
                            }
                        }));
                    }
                }
            }
        }
        "services" => {
            for ns in namespaces {
                for s in &ns.services {
                    if name_filter.is_some_and(|f| f != s.name) {
                        continue;
                    }
                    items.push(json!({
                        "apiVersion": "v1",
                        "kind": "Service",
                        "metadata": { "name": s.name, "namespace": ns.name },
                        "spec": {
                            "type": s.service_type,
                            "clusterIP": s.cluster_ip,
                            "selector": s.selector,
                            "ports": [{ "port": s.port, "targetPort": s.target_port }]
                        }
                    }));
                }
            }
        }
        "apirules" => {
            for ns in namespaces {
                for r in &ns.api_rules {
                    if name_filter.is_some_and(|f| f != r.name) {
                        continue;
                    }
                    items.push(json!({
                        "apiVersion": "gateway.kyma-project.io/v1beta1",
                        "kind": "APIRule",
                        "metadata": { "name": r.name, "namespace": ns.name },
                        "spec": {
                            "gateway": r.gateway,
                            "host": r.host,
                            "service": {
                                "name": r.service_name,
                                "port": r.service_port
                            },
                            "rules": [{
                                "path": "/.*",
                                "methods": r.methods,
                                "accessStrategies": [{ "handler": r.access_strategy }]
                            }]
                        },
                        "status": {
                            "APIRuleStatus": { "code": r.status }
                        }
                    }));
                }
            }
        }
        "servicebindings" => {
            for ns in namespaces {
                for b in &ns.service_bindings {
                    if name_filter.is_some_and(|f| f != b.name) {
                        continue;
                    }
                    items.push(json!({
                        "apiVersion": "services.cloud.sap.com/v1",
                        "kind": "ServiceBinding",
                        "metadata": { "name": b.name, "namespace": ns.name },
                        "spec": {
                            "serviceInstanceName": b.service_instance,
                            "secretName": b.secret_name
                        },
                        "status": { "ready": "True" }
                    }));
                }
            }
        }
        _ => {}
    }
}

fn find_workspace_file<'a>(files: &'a [WorkspaceFile], target: &str) -> Option<&'a WorkspaceFile> {
    let norm = target.trim_start_matches("./");
    let lower = norm.to_ascii_lowercase();
    let suffix = format!("/{lower}");
    files.iter().find(|f| {
        let fl = f.name.to_ascii_lowercase();
        fl == lower || fl.ends_with(&suffix)
    })
}

fn exec_apply(
    args: &[String],
    files: &[WorkspaceFile],
    topology: &mut PlatformTopology,
) -> (i32, Vec<String>, bool) {
    let Some(file_path) = flag_val(args, &["-f", "--filename"]) else {
        return (
            1,
            vec!["Usage: kubectl apply -f <workspace-file.yaml> [-n <ns>]".to_owned()],
            false,
        );
    };
    let cli_ns = flag_val(args, &["-n", "--namespace"]);
    let Some(ws_file) = find_workspace_file(files, file_path) else {
        return (
            1,
            vec![format!(
                "error: the path \"{file_path}\" does not exist in workspace files."
            )],
            false,
        );
    };

    let mut applied_lines = Vec::new();
    let actor = topology.target.user.clone();

    let mut docs: Vec<serde_yaml::Value> = Vec::new();
    for doc_de in serde_yaml::Deserializer::from_str(&ws_file.content) {
        match serde_yaml::Value::deserialize(doc_de) {
            Ok(val) if !val.is_null() => docs.push(val),
            Ok(_) => {}
            Err(err) => {
                return (
                    1,
                    vec![format!(
                        "error parsing YAML manifest '{}': {err}",
                        ws_file.name
                    )],
                    false,
                );
            }
        }
    }

    if docs.is_empty() {
        return (
            1,
            vec![format!(
                "error: no Kubernetes/Kyma resources found in '{}'.",
                ws_file.name
            )],
            false,
        );
    }

    let Some(sub) = topology.active_subaccount_mut() else {
        return (1, vec!["No active subaccount found.".to_owned()], false);
    };

    let mut audit_targets = Vec::new();

    for doc in docs {
        let kind = doc
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let meta = doc.get("metadata");
        let name = meta
            .and_then(|m| m.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("unnamed")
            .to_owned();
        let ns_name = cli_ns
            .or_else(|| {
                meta.and_then(|m| m.get("namespace"))
                    .and_then(|v| v.as_str())
            })
            .unwrap_or("default")
            .to_owned();
        let spec = doc.get("spec");

        match kind.to_ascii_lowercase().as_str() {
            "namespace" => {
                let existed = sub.kyma_namespaces.iter().any(|n| n.name == name);
                ensure_namespace(&mut sub.kyma_namespaces, &name);
                let verb = if existed { "configured" } else { "created" };
                applied_lines.push(format!("namespace/{name} {verb}"));
                audit_targets.push(format!("namespace/{name}"));
            }
            "deployment" => {
                let replicas = spec
                    .and_then(|s| s.get("replicas"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1) as u32;
                let image = spec
                    .and_then(|s| s.get("template"))
                    .and_then(|t| t.get("spec"))
                    .and_then(|s| s.get("containers"))
                    .and_then(|c| c.as_sequence())
                    .and_then(|seq| seq.first())
                    .and_then(|c| c.get("image"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("ghcr.io/sap-samples/kyma-workload:latest")
                    .to_owned();
                let ns = ensure_namespace(&mut sub.kyma_namespaces, &ns_name);
                let log_entry = format!(
                    "2027-01-01T00:05:00Z [{name}] INFO Applied deployment '{name}' ({image}, replicas={replicas}) on Kyma runtime on SAP platform"
                );
                let verb =
                    if let Some(existing) = ns.deployments.iter_mut().find(|d| d.name == name) {
                        existing.image = image;
                        existing.replicas = replicas;
                        existing.ready_replicas = replicas;
                        existing.status = "Running".to_owned();
                        existing.logs.push(log_entry);
                        "configured"
                    } else {
                        ns.deployments.push(KymaDeployment {
                            name: name.clone(),
                            image,
                            replicas,
                            ready_replicas: replicas,
                            status: "Running".to_owned(),
                            logs: vec![log_entry],
                        });
                        "created"
                    };
                applied_lines.push(format!("deployment.apps/{name} {verb}"));
                audit_targets.push(format!("{ns_name}/deployment/{name}"));
            }
            "service" => {
                let service_type = spec
                    .and_then(|s| s.get("type"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("ClusterIP")
                    .to_owned();
                let first_port = spec
                    .and_then(|s| s.get("ports"))
                    .and_then(|p| p.as_sequence())
                    .and_then(|seq| seq.first());
                let port = first_port
                    .and_then(|p| p.get("port"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(80) as u16;
                let target_port = first_port
                    .and_then(|p| p.get("targetPort"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(u64::from(port)) as u16;
                let mut selector = BTreeMap::new();
                if let Some(sel_map) = spec
                    .and_then(|s| s.get("selector"))
                    .and_then(|m| m.as_mapping())
                {
                    for (k, v) in sel_map {
                        if let (Some(ks), Some(vs)) = (k.as_str(), v.as_str()) {
                            selector.insert(ks.to_owned(), vs.to_owned());
                        }
                    }
                }
                let ns = ensure_namespace(&mut sub.kyma_namespaces, &ns_name);
                let octet = 50 + (ns.services.len() as u16 % 190);
                let verb = if let Some(existing) = ns.services.iter_mut().find(|s| s.name == name) {
                    existing.service_type = service_type;
                    existing.port = port;
                    existing.target_port = target_port;
                    existing.selector = selector;
                    "configured"
                } else {
                    ns.services.push(KymaService {
                        name: name.clone(),
                        service_type,
                        cluster_ip: format!("10.96.10.{octet}"),
                        port,
                        target_port,
                        selector,
                    });
                    "created"
                };
                applied_lines.push(format!("service/{name} {verb}"));
                audit_targets.push(format!("{ns_name}/service/{name}"));
            }
            "apirule" => {
                let host = spec
                    .and_then(|s| s.get("host"))
                    .and_then(|v| v.as_str())
                    .or_else(|| {
                        spec.and_then(|s| s.get("hosts"))
                            .and_then(|h| h.as_sequence())
                            .and_then(|seq| seq.first())
                            .and_then(|v| v.as_str())
                    })
                    .map(|h| {
                        if h.contains('.') {
                            h.to_owned()
                        } else {
                            format!("{h}.sandbox.kyma.ondemand.com")
                        }
                    })
                    .unwrap_or_else(|| format!("{name}.sandbox.kyma.ondemand.com"));
                let service_name = spec
                    .and_then(|s| s.get("service"))
                    .and_then(|sv| sv.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or(&name)
                    .to_owned();
                let service_port = spec
                    .and_then(|s| s.get("service"))
                    .and_then(|sv| sv.get("port"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(8080) as u16;
                let gateway = spec
                    .and_then(|s| s.get("gateway"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("kyma-system/kyma-gateway")
                    .to_owned();
                let first_rule = spec
                    .and_then(|s| s.get("rules"))
                    .and_then(|r| r.as_sequence())
                    .and_then(|seq| seq.first());
                let methods: Vec<String> = first_rule
                    .and_then(|r| r.get("methods"))
                    .and_then(|m| m.as_sequence())
                    .map(|seq| {
                        seq.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .filter(|v: &Vec<String>| !v.is_empty())
                    .unwrap_or_else(|| vec!["GET".to_owned(), "POST".to_owned()]);
                let access_strategy = first_rule
                    .and_then(|r| r.get("accessStrategies"))
                    .and_then(|a| a.as_sequence())
                    .and_then(|seq| seq.first())
                    .and_then(|a| a.get("handler"))
                    .and_then(|v| v.as_str())
                    .or_else(|| {
                        if first_rule.and_then(|r| r.get("jwt")).is_some() {
                            Some("jwt")
                        } else if first_rule
                            .and_then(|r| r.get("noAuth"))
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false)
                        {
                            Some("noop")
                        } else {
                            None
                        }
                    })
                    .unwrap_or("jwt")
                    .to_owned();

                let ns = ensure_namespace(&mut sub.kyma_namespaces, &ns_name);
                let verb = if let Some(existing) = ns.api_rules.iter_mut().find(|r| r.name == name)
                {
                    existing.host = host;
                    existing.service_name = service_name;
                    existing.service_port = service_port;
                    existing.gateway = gateway;
                    existing.methods = methods;
                    existing.access_strategy = access_strategy;
                    existing.status = "OK".to_owned();
                    "configured"
                } else {
                    ns.api_rules.push(KymaApiRule {
                        name: name.clone(),
                        host,
                        service_name,
                        service_port,
                        gateway,
                        methods,
                        access_strategy,
                        status: "OK".to_owned(),
                    });
                    "created"
                };
                applied_lines.push(format!("apirule.gateway.kyma-project.io/{name} {verb}"));
                audit_targets.push(format!("{ns_name}/apirule/{name}"));
            }
            "servicebinding" => {
                let service_instance = spec
                    .and_then(|s| s.get("serviceInstanceName"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("bookshop-xsuaa")
                    .to_owned();
                let secret_name = spec
                    .and_then(|s| s.get("secretName"))
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("{name}-secret"));
                let ns = ensure_namespace(&mut sub.kyma_namespaces, &ns_name);
                let verb = if let Some(existing) =
                    ns.service_bindings.iter_mut().find(|b| b.name == name)
                {
                    existing.service_instance = service_instance;
                    existing.secret_name = secret_name;
                    "configured"
                } else {
                    ns.service_bindings.push(KymaServiceBinding {
                        name: name.clone(),
                        service_instance,
                        secret_name,
                    });
                    "created"
                };
                applied_lines.push(format!(
                    "servicebinding.services.cloud.sap.com/{name} {verb}"
                ));
                audit_targets.push(format!("{ns_name}/servicebinding/{name}"));
            }
            other => {
                applied_lines.push(format!(
                    "warning: skipped unsupported manifest kind '{other}' ('{name}')"
                ));
            }
        }
    }

    topology.record_audit(
        actor,
        "kubectl.apply",
        ws_file.name.clone(),
        "SUCCESS",
        format!(
            "Applied {} resource(s) on Kyma runtime on SAP platform: {}",
            audit_targets.len(),
            audit_targets.join(", ")
        ),
    );

    (0, applied_lines, false)
}

fn exec_describe(args: &[String], topology: &PlatformTopology) -> (i32, Vec<String>, bool) {
    let ns_name = flag_val(args, &["-n", "--namespace"]).unwrap_or("default");
    let pos = positional(args, &["-n", "--namespace"]);
    if pos.len() < 2 {
        return (
            1,
            vec!["Usage: kubectl describe <kind> <name> [-n <ns>]".to_owned()],
            false,
        );
    }
    let Some(kind) = normalize_kind(pos[0]) else {
        return (
            1,
            vec![format!("Unknown resource kind '{}'.", pos[0])],
            false,
        );
    };
    let name = pos[1];
    let Some(sub) = topology.active_subaccount() else {
        return (1, vec!["No active subaccount found.".to_owned()], false);
    };

    if kind == "namespaces" {
        if let Some(ns) = sub.kyma_namespaces.iter().find(|n| n.name == name) {
            return (
                0,
                vec![
                    format!("Name:         {}", ns.name),
                    "Status:       Active".to_owned(),
                    format!("Deployments:  {}", ns.deployments.len()),
                    format!("Services:     {}", ns.services.len()),
                    format!("APIRules:     {}", ns.api_rules.len()),
                    format!("Bindings:     {}", ns.service_bindings.len()),
                ],
                false,
            );
        }
        return (1, vec![format!("namespaces \"{name}\" not found")], false);
    }

    let Some(ns) = sub.kyma_namespaces.iter().find(|n| n.name == ns_name) else {
        return (
            1,
            vec![format!(
                "Namespace '{ns_name}' not found on Kyma runtime on SAP platform."
            )],
            false,
        );
    };

    match kind {
        "deployments" | "pods" => {
            let deploy = ns
                .deployments
                .iter()
                .find(|d| d.name == name || name.starts_with(&format!("{}-", d.name)));
            if let Some(d) = deploy {
                (
                    0,
                    vec![
                        format!("Name:         {}", d.name),
                        format!("Namespace:    {}", ns.name),
                        "Runtime:      Kyma runtime on SAP platform".to_owned(),
                        format!("Image:        {}", d.image),
                        format!(
                            "Replicas:     {} desired | {} ready",
                            d.replicas, d.ready_replicas
                        ),
                        format!("Status:       {}", d.status),
                    ],
                    false,
                )
            } else {
                (
                    1,
                    vec![format!(
                        "{kind} \"{name}\" not found in namespace \"{ns_name}\""
                    )],
                    false,
                )
            }
        }
        "services" => {
            if let Some(s) = ns.services.iter().find(|s| s.name == name) {
                (
                    0,
                    vec![
                        format!("Name:         {}", s.name),
                        format!("Namespace:    {}", ns.name),
                        format!("Type:         {}", s.service_type),
                        format!("ClusterIP:    {}", s.cluster_ip),
                        format!("Port:         {}/TCP -> {}", s.port, s.target_port),
                    ],
                    false,
                )
            } else {
                (
                    1,
                    vec![format!(
                        "services \"{name}\" not found in namespace \"{ns_name}\""
                    )],
                    false,
                )
            }
        }
        "apirules" => {
            if let Some(r) = ns.api_rules.iter().find(|r| r.name == name) {
                (
                    0,
                    vec![
                        format!("Name:            {}", r.name),
                        format!("Namespace:       {}", ns.name),
                        format!("Gateway:         {}", r.gateway),
                        format!("Host:            https://{}", r.host),
                        format!("Target Service:  {}:{}", r.service_name, r.service_port),
                        format!("Methods:         {}", r.methods.join(", ")),
                        format!("Access Strategy: {}", r.access_strategy),
                        format!("Status:          {}", r.status),
                    ],
                    false,
                )
            } else {
                (
                    1,
                    vec![format!(
                        "apirules \"{name}\" not found in namespace \"{ns_name}\""
                    )],
                    false,
                )
            }
        }
        "servicebindings" => {
            if let Some(b) = ns.service_bindings.iter().find(|b| b.name == name) {
                (
                    0,
                    vec![
                        format!("Name:             {}", b.name),
                        format!("Namespace:        {}", ns.name),
                        format!("Service Instance: {}", b.service_instance),
                        format!("Secret Name:      {}", b.secret_name),
                        "Status:           Ready".to_owned(),
                    ],
                    false,
                )
            } else {
                (
                    1,
                    vec![format!(
                        "servicebindings \"{name}\" not found in namespace \"{ns_name}\""
                    )],
                    false,
                )
            }
        }
        _ => (1, vec![format!("Cannot describe kind '{kind}'")], false),
    }
}

fn exec_logs(args: &[String], topology: &PlatformTopology) -> (i32, Vec<String>, bool) {
    let ns_name = flag_val(args, &["-n", "--namespace"]).unwrap_or("default");
    let pos = positional(args, &["-n", "--namespace", "-c", "--container", "--tail"]);
    let Some(&raw_target) = pos.first() else {
        return (
            1,
            vec!["Usage: kubectl logs <deployment/name|pod-name> [-n <ns>]".to_owned()],
            false,
        );
    };
    let target = raw_target
        .strip_prefix("deployment/")
        .or_else(|| raw_target.strip_prefix("deploy/"))
        .or_else(|| raw_target.strip_prefix("pod/"))
        .or_else(|| raw_target.strip_prefix("po/"))
        .unwrap_or(raw_target);

    let Some(ns) = topology
        .active_subaccount()
        .and_then(|s| s.kyma_namespaces.iter().find(|n| n.name == ns_name))
    else {
        return (1, vec![format!("Namespace '{ns_name}' not found.")], false);
    };

    let Some(deploy) = ns
        .deployments
        .iter()
        .find(|d| d.name == target || target.starts_with(&format!("{}-", d.name)))
    else {
        return (
            1,
            vec![format!(
                "Error from Kyma runtime on SAP platform: pod/deployment \"{target}\" not found in namespace \"{ns_name}\""
            )],
            false,
        );
    };

    let mut lines = vec![format!(
        "Logs for '{}/{}' (SAP Application Logging service on SAP platform):",
        ns.name, deploy.name
    )];
    if deploy.logs.is_empty() {
        lines.push(format!(
            "2027-01-01T00:05:01Z [{}] INFO Container running ({})",
            deploy.name, deploy.image
        ));
    } else {
        lines.extend(deploy.logs.clone());
    }
    (0, lines, false)
}

fn exec_delete(
    args: &[String],
    _files: &[WorkspaceFile],
    topology: &mut PlatformTopology,
) -> (i32, Vec<String>, bool) {
    let ns_name = flag_val(args, &["-n", "--namespace"]).unwrap_or("default");
    let pos = positional(args, &["-n", "--namespace", "-f", "--filename"]);
    if pos.len() < 2 {
        return (
            1,
            vec!["Usage: kubectl delete <kind> <name> [-n <ns>]".to_owned()],
            false,
        );
    }
    let Some(kind) = normalize_kind(pos[0]) else {
        return (
            1,
            vec![format!("Unknown resource kind '{}'.", pos[0])],
            false,
        );
    };
    let name = pos[1];
    let actor = topology.target.user.clone();
    let Some(sub) = topology.active_subaccount_mut() else {
        return (1, vec!["No active subaccount found.".to_owned()], false);
    };

    if kind == "namespaces" {
        let before = sub.kyma_namespaces.len();
        sub.kyma_namespaces.retain(|n| n.name != name);
        if sub.kyma_namespaces.len() == before {
            return (1, vec![format!("namespaces \"{name}\" not found")], false);
        }
        topology.record_audit(
            actor,
            "kubectl.delete",
            format!("namespace/{name}"),
            "SUCCESS",
            format!("Deleted namespace '{name}' on Kyma runtime on SAP platform"),
        );
        return (0, vec![format!("namespace \"{name}\" deleted")], false);
    }

    let Some(ns) = sub.kyma_namespaces.iter_mut().find(|n| n.name == ns_name) else {
        return (1, vec![format!("Namespace '{ns_name}' not found.")], false);
    };

    let deleted_label = match kind {
        "deployments" => {
            let before = ns.deployments.len();
            ns.deployments.retain(|d| d.name != name);
            (ns.deployments.len() < before).then(|| format!("deployment.apps \"{name}\" deleted"))
        }
        "services" => {
            let before = ns.services.len();
            ns.services.retain(|s| s.name != name);
            (ns.services.len() < before).then(|| format!("service \"{name}\" deleted"))
        }
        "apirules" => {
            let before = ns.api_rules.len();
            ns.api_rules.retain(|r| r.name != name);
            (ns.api_rules.len() < before)
                .then(|| format!("apirule.gateway.kyma-project.io \"{name}\" deleted"))
        }
        "servicebindings" => {
            let before = ns.service_bindings.len();
            ns.service_bindings.retain(|b| b.name != name);
            (ns.service_bindings.len() < before)
                .then(|| format!("servicebinding.services.cloud.sap.com \"{name}\" deleted"))
        }
        _ => None,
    };

    let Some(msg) = deleted_label else {
        return (
            1,
            vec![format!(
                "{kind} \"{name}\" not found in namespace \"{ns_name}\""
            )],
            false,
        );
    };

    topology.record_audit(
        actor,
        "kubectl.delete",
        format!("{ns_name}/{kind}/{name}"),
        "SUCCESS",
        format!("Deleted {kind}/{name} on Kyma runtime on SAP platform"),
    );

    (0, vec![msg], false)
}
