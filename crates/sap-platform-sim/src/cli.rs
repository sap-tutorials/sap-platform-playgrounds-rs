//! Interactive `btp`, `cf`, and `mbt` CLI parser and executor mutating the live
//! in-memory SAP Business AI Platform topology.

use crate::mta::{MtaDocument, simulate_mta_deploy};
use crate::topology::{
    CfApp, CfOrg, CfRoute, CfServiceBinding, CfServiceInstance, CfSpace, Entitlement,
    PlatformTopology, Subaccount, service_display_name,
};
use sap_playground_core::diagnostics::ConsoleBuffer;
use sap_playground_core::{
    ConsoleLevel, DiagnosticSeverity, PlaygroundDiagnostic, QuickFix, TextEdit, WorkspaceFile,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliCommandResult {
    pub command: String,
    pub exit_code: i32,
    pub output: Vec<String>,
}

/// Splits a shell-like command line into arguments, respecting single/double quotes,
/// backslash escapes, and unquoted `#` comments.
pub fn split_shell_args(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_token = false;

    for ch in line.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }
        if ch == '\\' && !in_single {
            escaped = true;
            has_token = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            has_token = true;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            has_token = true;
            continue;
        }
        if ch == '#' && !in_single && !in_double && !has_token {
            break;
        }
        if ch.is_whitespace() && !in_single && !in_double {
            if has_token {
                args.push(std::mem::take(&mut current));
                has_token = false;
            }
            continue;
        }
        current.push(ch);
        has_token = true;
    }

    if has_token {
        args.push(current);
    }
    args
}

/// Executes a sequence of `btp`, `cf`, or `mbt` CLI command lines against `topology`.
pub fn execute_cli_commands(
    commands: &[String],
    _files: &[WorkspaceFile],
    topology: &mut PlatformTopology,
    mta_doc: Option<&MtaDocument>,
    console: &mut ConsoleBuffer,
    diagnostics: &mut Vec<PlaygroundDiagnostic>,
) -> Vec<CliCommandResult> {
    let mut results = Vec::new();
    let mut line_no = 0usize;

    for raw_block in commands {
        for raw_line in raw_block.lines() {
            line_no += 1;
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let args = split_shell_args(trimmed);
            if args.is_empty() {
                continue;
            }

            console.push(ConsoleLevel::Info, format!("$ {trimmed}"));

            let res = match args[0].as_str() {
                "btp" => exec_btp(trimmed, &args[1..], topology, console),
                "cf" => exec_cf(
                    trimmed,
                    line_no,
                    &args[1..],
                    topology,
                    mta_doc,
                    console,
                    diagnostics,
                ),
                "mbt" => exec_mbt(trimmed, &args[1..], mta_doc, console),
                other => {
                    let msg = format!(
                        "Unknown command '{other}'. Supported CLIs in SAP Business AI Platform sandbox: btp, cf, mbt."
                    );
                    console.push(ConsoleLevel::Error, &msg);
                    CliCommandResult {
                        command: trimmed.to_owned(),
                        exit_code: 1,
                        output: vec![msg],
                    }
                }
            };
            results.push(res);
        }
    }

    results
}

fn flag_value<'a>(args: &'a [String], names: &[&str]) -> Option<&'a str> {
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

fn positional_args<'a>(args: &'a [String], value_flags: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if value_flags.iter().any(|f| arg == f) {
            skip_next = true;
            continue;
        }
        if arg.starts_with('-') {
            continue;
        }
        out.push(arg.as_str());
    }
    out
}

fn ok_res(cmd: &str, lines: Vec<String>, console: &mut ConsoleBuffer) -> CliCommandResult {
    for l in &lines {
        console.push(ConsoleLevel::Info, l);
    }
    CliCommandResult {
        command: cmd.to_owned(),
        exit_code: 0,
        output: lines,
    }
}

fn err_res(cmd: &str, msg: String, console: &mut ConsoleBuffer) -> CliCommandResult {
    console.push(ConsoleLevel::Error, &msg);
    CliCommandResult {
        command: cmd.to_owned(),
        exit_code: 1,
        output: vec![msg],
    }
}

fn exec_btp(
    full_cmd: &str,
    args: &[String],
    topology: &mut PlatformTopology,
    console: &mut ConsoleBuffer,
) -> CliCommandResult {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" || args[0] == "help" {
        return ok_res(
            full_cmd,
            vec![
                "SAP Business AI Platform CLI (`btp`) — Educational Sandbox".to_owned(),
                "Supported commands:".to_owned(),
                "  btp login [--url <url>] [--subdomain <subd>] [--user <email>]".to_owned(),
                "  btp target [--global-account <id>] [--subaccount <id>]".to_owned(),
                "  btp get accounts/global-account".to_owned(),
                "  btp list accounts/subaccount".to_owned(),
                "  btp create accounts/subaccount --display-name <name> --region <region> --subdomain <subd>".to_owned(),
                "  btp list accounts/entitlement [--for-subaccount <id>]".to_owned(),
                "  btp assign accounts/entitlement --to-subaccount <id> --for-service <svc> --plan <plan> --amount <n>".to_owned(),
                "  btp list services/instance".to_owned(),
                "  btp create services/instance --name <name> --offering-name <svc> --plan-name <plan>".to_owned(),
            ],
            console,
        );
    }

    let actor = topology.target.user.clone();
    match args[0].as_str() {
        "login" => {
            if let Some(user) = flag_value(&args[1..], &["--user", "-u"]) {
                topology.target.user = user.to_owned();
            }
            if let Some(sub) = flag_value(&args[1..], &["--subdomain"])
                && let Some(found) = topology
                    .subaccounts
                    .iter()
                    .find(|s| s.subdomain == sub || s.id == sub || s.name == sub)
            {
                topology.target.subaccount_id = found.id.clone();
            }
            topology.target.logged_in_btp = true;
            topology.record_audit(
                topology.target.user.clone(),
                "btp.login",
                topology.global_account.id.clone(),
                "SUCCESS",
                "Authenticated to SAP Business AI Platform CLI sandbox",
            );
            ok_res(
                full_cmd,
                vec![
                    format!(
                        "Authentication successful for '{}' on SAP Business AI Platform.",
                        topology.target.user
                    ),
                    format!(
                        "Targeted Global Account: {} ({})",
                        topology.global_account.display_name, topology.global_account.id
                    ),
                ],
                console,
            )
        }
        "target" => {
            if let Some(ga) = flag_value(&args[1..], &["--global-account", "-ga"]) {
                topology.target.global_account_id = ga.to_owned();
            }
            if let Some(sa) = flag_value(&args[1..], &["--subaccount", "-sa"]) {
                if let Some(found) = topology
                    .subaccounts
                    .iter()
                    .find(|s| s.id == sa || s.name == sa || s.subdomain == sa)
                {
                    topology.target.subaccount_id = found.id.clone();
                } else {
                    return err_res(
                        full_cmd,
                        format!(
                            "Subaccount '{sa}' not found in global account '{}' on SAP Business AI Platform.",
                            topology.global_account.id
                        ),
                        console,
                    );
                }
            }
            let sub_name = topology
                .active_subaccount()
                .map(|s| format!("{} ({})", s.display_name, s.id))
                .unwrap_or_else(|| "none".to_owned());
            ok_res(
                full_cmd,
                vec![
                    "Current SAP Business AI Platform CLI target:".to_owned(),
                    format!("  User:           {}", topology.target.user),
                    format!(
                        "  Global Account: {} ({})",
                        topology.global_account.display_name, topology.global_account.id
                    ),
                    format!("  Subaccount:     {sub_name}"),
                ],
                console,
            )
        }
        "get" => {
            let resource = args.get(1).map(String::as_str).unwrap_or("");
            if resource == "accounts/global-account" {
                let ga = &topology.global_account;
                ok_res(
                    full_cmd,
                    vec![
                        format!("Global Account ID:   {}", ga.id),
                        format!("Display Name:        {}", ga.display_name),
                        format!("Commercial Model:    {}", ga.commercial_model),
                        format!("Region Host:         {}", ga.region_host),
                        format!("Subaccounts:         {}", topology.subaccounts.len()),
                    ],
                    console,
                )
            } else {
                err_res(
                    full_cmd,
                    format!(
                        "Unsupported 'btp get' resource '{resource}'. Try 'btp get accounts/global-account'."
                    ),
                    console,
                )
            }
        }
        "list" => {
            let resource = args.get(1).map(String::as_str).unwrap_or("");
            match resource {
                "accounts/subaccount" | "accounts/subaccounts" => {
                    let mut lines = vec![format!(
                        "{:<20} {:<24} {:<10} {:<24}",
                        "ID", "DISPLAY NAME", "REGION", "SUBDOMAIN"
                    )];
                    for s in &topology.subaccounts {
                        lines.push(format!(
                            "{:<20} {:<24} {:<10} {:<24}",
                            s.id, s.display_name, s.region, s.subdomain
                        ));
                    }
                    ok_res(full_cmd, lines, console)
                }
                "accounts/entitlement" | "accounts/entitlements" => {
                    let target_sa = flag_value(&args[2..], &["--for-subaccount", "--subaccount"])
                        .unwrap_or(&topology.target.subaccount_id);
                    let Some(sub) = topology
                        .subaccounts
                        .iter()
                        .find(|s| s.id == target_sa || s.name == target_sa)
                    else {
                        return err_res(
                            full_cmd,
                            format!("Subaccount '{target_sa}' not found."),
                            console,
                        );
                    };
                    let mut lines = vec![format!(
                        "Entitlements for subaccount '{}' ({}):",
                        sub.display_name, sub.id
                    )];
                    lines.push(format!(
                        "{:<22} {:<16} {:<8} {:<8} {}",
                        "SERVICE", "PLAN", "ASSIGNED", "USED", "DISPLAY NAME"
                    ));
                    for e in &sub.entitlements {
                        lines.push(format!(
                            "{:<22} {:<16} {:<8} {:<8} {}",
                            e.service_name, e.plan, e.assigned, e.used, e.service_display_name
                        ));
                    }
                    ok_res(full_cmd, lines, console)
                }
                "services/instance" | "services/instances" => {
                    let mut lines = vec![format!(
                        "{:<24} {:<18} {:<14} {:<18} {}",
                        "NAME", "OFFERING", "PLAN", "STATUS", "DISPLAY NAME"
                    )];
                    if let Some(space) = topology.active_space() {
                        for inst in &space.service_instances {
                            lines.push(format!(
                                "{:<24} {:<18} {:<14} {:<18} {}",
                                inst.name, inst.service, inst.plan, inst.status, inst.display_name
                            ));
                        }
                    }
                    ok_res(full_cmd, lines, console)
                }
                other => err_res(
                    full_cmd,
                    format!("Unsupported 'btp list' target '{other}'."),
                    console,
                ),
            }
        }
        "create" => {
            let resource = args.get(1).map(String::as_str).unwrap_or("");
            match resource {
                "accounts/subaccount" => {
                    let display_name = flag_value(&args[2..], &["--display-name", "--name"])
                        .unwrap_or("new-sandbox");
                    let region = flag_value(&args[2..], &["--region"]).unwrap_or("eu10");
                    let slug = display_name
                        .to_ascii_lowercase()
                        .replace(|c: char| !c.is_ascii_alphanumeric(), "-");
                    let subdomain = flag_value(&args[2..], &["--subdomain"])
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("{slug}-{region}"));
                    let id = slug.clone();

                    if topology.subaccounts.iter().any(|s| s.id == id) {
                        return err_res(
                            full_cmd,
                            format!("Subaccount '{id}' already exists."),
                            console,
                        );
                    }

                    let cf_org = CfOrg {
                        id: format!("org-{id}"),
                        name: format!("{id}-org"),
                        api_endpoint: format!("https://api.cf.{region}.hana.ondemand.com"),
                        spaces: vec![CfSpace {
                            id: format!("space-{id}-dev"),
                            name: "dev".to_owned(),
                            apps: Vec::new(),
                            service_instances: Vec::new(),
                            service_bindings: Vec::new(),
                            routes: Vec::new(),
                        }],
                    };

                    topology.subaccounts.push(Subaccount {
                        id: id.clone(),
                        name: id.clone(),
                        display_name: display_name.to_owned(),
                        region: region.to_owned(),
                        subdomain: subdomain.clone(),
                        directory_id: topology.directories.first().map(|d| d.id.clone()),
                        entitlements: Vec::new(),
                        cf_org: Some(cf_org),
                        kyma_namespaces: Vec::new(),
                    });
                    if let Some(dir) = topology.directories.first_mut() {
                        dir.subaccount_ids.push(id.clone());
                    }
                    topology.record_audit(
                        actor,
                        "btp.create.subaccount",
                        id.clone(),
                        "SUCCESS",
                        format!("Created subaccount '{display_name}' in region {region}"),
                    );
                    ok_res(
                        full_cmd,
                        vec![format!(
                            "Created subaccount '{display_name}' (id: {id}, region: {region}, subdomain: {subdomain}) on SAP Business AI Platform."
                        )],
                        console,
                    )
                }
                "services/instance" => {
                    let name = flag_value(&args[2..], &["--name"]);
                    let offering = flag_value(&args[2..], &["--offering-name", "--service", "-s"]);
                    let plan =
                        flag_value(&args[2..], &["--plan-name", "--plan", "-p"]).unwrap_or("lite");
                    let (Some(name), Some(offering)) = (name, offering) else {
                        return err_res(
                            full_cmd,
                            "Usage: btp create services/instance --name <name> --offering-name <service> --plan-name <plan>".to_owned(),
                            console,
                        );
                    };
                    let display = service_display_name(offering);
                    if let Some(space) = topology.active_space_mut() {
                        if space.service_instances.iter().any(|s| s.name == name) {
                            return err_res(
                                full_cmd,
                                format!("Service instance '{name}' already exists."),
                                console,
                            );
                        }
                        space.service_instances.push(CfServiceInstance {
                            name: name.to_owned(),
                            service: offering.to_owned(),
                            display_name: display.clone(),
                            plan: plan.to_owned(),
                            status: "create succeeded".to_owned(),
                            bound_apps: Vec::new(),
                            parameters: serde_json::json!({}),
                            tags: vec![offering.to_owned()],
                        });
                    }
                    topology.record_audit(
                        actor,
                        "btp.create.service-instance",
                        name,
                        "SUCCESS",
                        format!("Provisioned {display} ({offering}/{plan})"),
                    );
                    ok_res(
                        full_cmd,
                        vec![format!(
                            "Created service instance '{name}' ({display}, plan: {plan})."
                        )],
                        console,
                    )
                }
                other => err_res(
                    full_cmd,
                    format!("Unsupported 'btp create' target '{other}'."),
                    console,
                ),
            }
        }
        "assign" => {
            let resource = args.get(1).map(String::as_str).unwrap_or("");
            if resource != "accounts/entitlement" {
                return err_res(
                    full_cmd,
                    format!(
                        "Unsupported 'btp assign' target '{resource}'. Try 'btp assign accounts/entitlement'."
                    ),
                    console,
                );
            }
            let target_sa = flag_value(&args[2..], &["--to-subaccount", "--subaccount"])
                .unwrap_or(&topology.target.subaccount_id)
                .to_owned();
            let Some(service) = flag_value(&args[2..], &["--for-service", "--service"]) else {
                return err_res(
                    full_cmd,
                    "Missing required flag '--for-service' for 'btp assign accounts/entitlement'."
                        .to_owned(),
                    console,
                );
            };
            let plan = flag_value(&args[2..], &["--plan"]).unwrap_or("standard");
            let amount: u32 = flag_value(&args[2..], &["--amount"])
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(1);
            let display = service_display_name(service);

            let Some(sub) = topology
                .subaccounts
                .iter_mut()
                .find(|s| s.id == target_sa || s.name == target_sa)
            else {
                return err_res(
                    full_cmd,
                    format!("Subaccount '{target_sa}' not found."),
                    console,
                );
            };

            if let Some(existing) = sub
                .entitlements
                .iter_mut()
                .find(|e| e.service_name == service && e.plan == plan)
            {
                existing.assigned = amount;
                existing.quota = existing.quota.max(amount);
            } else {
                sub.entitlements.push(Entitlement {
                    service_name: service.to_owned(),
                    service_display_name: display.clone(),
                    plan: plan.to_owned(),
                    quota: amount,
                    assigned: amount,
                    used: 0,
                });
            }

            topology.record_audit(
                actor,
                "btp.assign.entitlement",
                target_sa.clone(),
                "SUCCESS",
                format!("Assigned {amount} unit(s) of {display} ({plan}) to {target_sa}"),
            );
            ok_res(
                full_cmd,
                vec![format!(
                    "Assigned {amount} unit(s) of {display} (offering: {service}, plan: {plan}) to subaccount '{target_sa}'."
                )],
                console,
            )
        }
        other => err_res(
            full_cmd,
            format!(
                "Unsupported 'btp' subcommand '{other}'. Run 'btp --help' to list supported commands."
            ),
            console,
        ),
    }
}

fn exec_cf(
    full_cmd: &str,
    line_no: usize,
    args: &[String],
    topology: &mut PlatformTopology,
    mta_doc: Option<&MtaDocument>,
    console: &mut ConsoleBuffer,
    diagnostics: &mut Vec<PlaygroundDiagnostic>,
) -> CliCommandResult {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" || args[0] == "help" {
        return ok_res(
            full_cmd,
            vec![
                "Cloud Foundry runtime on SAP platform CLI (`cf` v8) — Educational Sandbox"
                    .to_owned(),
                "Supported commands:".to_owned(),
                "  cf login [-a <api>] [-o <org>] [-s <space>] [-u <user>]".to_owned(),
                "  cf target [-o <org>] [-s <space>]".to_owned(),
                "  cf apps | cf services | cf routes".to_owned(),
                "  cf create-service <service> <plan> <instance> [-c <json>]".to_owned(),
                "  cf delete-service <instance> [-f]".to_owned(),
                "  cf bind-service <app> <instance> | cf unbind-service <app> <instance>"
                    .to_owned(),
                "  cf push <app> [-m <mem>] [-i <instances>] [-b <buildpack>]".to_owned(),
                "  cf deploy <archive.mtar>".to_owned(),
                "  cf env <app> | cf logs <app> --recent | cf restart <app>".to_owned(),
            ],
            console,
        );
    }

    let actor = topology.target.user.clone();
    match args[0].as_str() {
        "login" => {
            if let Some(u) = flag_value(&args[1..], &["-u"]) {
                topology.target.user = u.to_owned();
            }
            if let Some(o) = flag_value(&args[1..], &["-o"]) {
                topology.target.cf_org = o.to_owned();
            }
            if let Some(s) = flag_value(&args[1..], &["-s"]) {
                topology.target.cf_space = s.to_owned();
            }
            topology.target.logged_in_cf = true;
            topology.record_audit(
                topology.target.user.clone(),
                "cf.login",
                format!("{}/{}", topology.target.cf_org, topology.target.cf_space),
                "SUCCESS",
                "Logged in to Cloud Foundry runtime on SAP platform",
            );
            ok_res(
                full_cmd,
                vec![
                    format!(
                        "Authenticated to Cloud Foundry runtime on SAP platform as '{}'.",
                        topology.target.user
                    ),
                    format!(
                        "Org: {}  |  Space: {}",
                        topology.target.cf_org, topology.target.cf_space
                    ),
                ],
                console,
            )
        }
        "target" => {
            if let Some(o) = flag_value(&args[1..], &["-o"]) {
                topology.target.cf_org = o.to_owned();
            }
            if let Some(s) = flag_value(&args[1..], &["-s"]) {
                topology.target.cf_space = s.to_owned();
                if let Some(sub) = topology.active_subaccount_mut()
                    && let Some(org) = sub.cf_org.as_mut()
                    && !org.spaces.iter().any(|sp| sp.name == s)
                {
                    org.spaces.push(CfSpace {
                        id: format!("space-{s}"),
                        name: s.to_owned(),
                        apps: Vec::new(),
                        service_instances: Vec::new(),
                        service_bindings: Vec::new(),
                        routes: Vec::new(),
                    });
                }
            }
            let api = topology
                .active_subaccount()
                .and_then(|s| s.cf_org.as_ref())
                .map(|o| o.api_endpoint.as_str())
                .unwrap_or("https://api.cf.eu10.hana.ondemand.com");
            ok_res(
                full_cmd,
                vec![
                    format!("API endpoint:   {api} (Cloud Foundry runtime on SAP platform)"),
                    format!("User:           {}", topology.target.user),
                    format!("Org:            {}", topology.target.cf_org),
                    format!("Space:          {}", topology.target.cf_space),
                ],
                console,
            )
        }
        "apps" | "a" => {
            let mut lines = vec![format!(
                "{:<22} {:<10} {:<10} {:<8} {}",
                "NAME", "STATE", "INSTANCES", "MEMORY", "ROUTES"
            )];
            if let Some(space) = topology.active_space() {
                for app in &space.apps {
                    lines.push(format!(
                        "{:<22} {:<10} {:<10} {:<8} {}",
                        app.name,
                        app.state,
                        app.instances,
                        format!("{}M", app.memory_mb),
                        app.routes.join(", ")
                    ));
                }
            }
            ok_res(full_cmd, lines, console)
        }
        "services" | "s" => {
            let mut lines = vec![format!(
                "{:<24} {:<18} {:<14} {:<24} {}",
                "NAME", "SERVICE", "PLAN", "BOUND APPS", "STATUS"
            )];
            if let Some(space) = topology.active_space() {
                for svc in &space.service_instances {
                    lines.push(format!(
                        "{:<24} {:<18} {:<14} {:<24} {}",
                        svc.name,
                        svc.service,
                        svc.plan,
                        svc.bound_apps.join(", "),
                        svc.status
                    ));
                }
            }
            ok_res(full_cmd, lines, console)
        }
        "create-service" | "cs" => {
            let pos = positional_args(&args[1..], &["-c", "-t"]);
            if pos.len() < 3 {
                return err_res(
                    full_cmd,
                    "Usage: cf create-service <service> <plan> <instance> [-c <json>]".to_owned(),
                    console,
                );
            }
            let (service, plan, instance) = (pos[0], pos[1], pos[2]);
            let params: serde_json::Value = flag_value(&args[1..], &["-c"])
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_else(|| serde_json::json!({}));
            let display = service_display_name(service);

            if let Some(space) = topology.active_space_mut() {
                if space.service_instances.iter().any(|s| s.name == instance) {
                    return err_res(
                        full_cmd,
                        format!(
                            "Service instance '{instance}' already exists in space '{}'.",
                            space.name
                        ),
                        console,
                    );
                }
                space.service_instances.push(CfServiceInstance {
                    name: instance.to_owned(),
                    service: service.to_owned(),
                    display_name: display.clone(),
                    plan: plan.to_owned(),
                    status: "create succeeded".to_owned(),
                    bound_apps: Vec::new(),
                    parameters: params,
                    tags: vec![service.to_owned()],
                });
            }
            topology.record_audit(
                actor,
                "cf.create-service",
                instance,
                "SUCCESS",
                format!("Created {display} ({service}/{plan})"),
            );
            ok_res(
                full_cmd,
                vec![format!(
                    "Creating service instance '{instance}' ({display}, plan '{plan}') in space '{}' ... OK",
                    topology.target.cf_space
                )],
                console,
            )
        }
        "delete-service" | "ds" => {
            let pos = positional_args(&args[1..], &[]);
            let Some(&instance) = pos.first() else {
                return err_res(
                    full_cmd,
                    "Usage: cf delete-service <instance>".to_owned(),
                    console,
                );
            };
            let removed = if let Some(space) = topology.active_space_mut() {
                let before = space.service_instances.len();
                space.service_instances.retain(|s| s.name != instance);
                space
                    .service_bindings
                    .retain(|b| b.service_instance != instance);
                for app in &mut space.apps {
                    app.bound_services.retain(|s| s != instance);
                }
                space.service_instances.len() < before
            } else {
                false
            };
            if !removed {
                return err_res(
                    full_cmd,
                    format!("Service instance '{instance}' not found."),
                    console,
                );
            }
            topology.record_audit(
                actor,
                "cf.delete-service",
                instance,
                "SUCCESS",
                format!("Deleted service instance '{instance}'"),
            );
            ok_res(
                full_cmd,
                vec![format!("Deleted service instance '{instance}' ... OK")],
                console,
            )
        }
        "bind-service" | "bs" => {
            let pos = positional_args(&args[1..], &["-c", "--binding-name"]);
            if pos.len() < 2 {
                return err_res(
                    full_cmd,
                    "Usage: cf bind-service <app> <service-instance>".to_owned(),
                    console,
                );
            }
            let (app_name, svc_name) = (pos[0], pos[1]);
            let binding_name = flag_value(&args[1..], &["--binding-name"])
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{app_name}-{svc_name}"));

            let Some(space) = topology.active_space_mut() else {
                return err_res(
                    full_cmd,
                    "No active Cloud Foundry space.".to_owned(),
                    console,
                );
            };
            if !space.apps.iter().any(|a| a.name == app_name) {
                return err_res(
                    full_cmd,
                    format!("App '{app_name}' not found in space '{}'.", space.name),
                    console,
                );
            }
            if !space.service_instances.iter().any(|s| s.name == svc_name) {
                return err_res(
                    full_cmd,
                    format!(
                        "Service instance '{svc_name}' not found in space '{}'.",
                        space.name
                    ),
                    console,
                );
            }
            if let Some(app) = space.apps.iter_mut().find(|a| a.name == app_name)
                && !app.bound_services.iter().any(|s| s == svc_name)
            {
                app.bound_services.push(svc_name.to_owned());
            }
            if let Some(inst) = space
                .service_instances
                .iter_mut()
                .find(|s| s.name == svc_name)
                && !inst.bound_apps.iter().any(|a| a == app_name)
            {
                inst.bound_apps.push(app_name.to_owned());
            }
            if !space
                .service_bindings
                .iter()
                .any(|b| b.app_name == app_name && b.service_instance == svc_name)
            {
                space.service_bindings.push(CfServiceBinding {
                    app_name: app_name.to_owned(),
                    service_instance: svc_name.to_owned(),
                    binding_name,
                });
            }
            topology.record_audit(
                actor,
                "cf.bind-service",
                format!("{app_name}->{svc_name}"),
                "SUCCESS",
                format!("Bound service '{svc_name}' to app '{app_name}'"),
            );
            ok_res(
                full_cmd,
                vec![format!(
                    "Bound service '{svc_name}' to app '{app_name}'. Run 'cf env {app_name}' to inspect VCAP_SERVICES."
                )],
                console,
            )
        }
        "unbind-service" | "us" => {
            let pos = positional_args(&args[1..], &[]);
            if pos.len() < 2 {
                return err_res(
                    full_cmd,
                    "Usage: cf unbind-service <app> <service-instance>".to_owned(),
                    console,
                );
            }
            let (app_name, svc_name) = (pos[0], pos[1]);
            if let Some(space) = topology.active_space_mut() {
                if let Some(app) = space.apps.iter_mut().find(|a| a.name == app_name) {
                    app.bound_services.retain(|s| s != svc_name);
                }
                if let Some(inst) = space
                    .service_instances
                    .iter_mut()
                    .find(|s| s.name == svc_name)
                {
                    inst.bound_apps.retain(|a| a != app_name);
                }
                space
                    .service_bindings
                    .retain(|b| !(b.app_name == app_name && b.service_instance == svc_name));
            }
            topology.record_audit(
                actor,
                "cf.unbind-service",
                format!("{app_name}->{svc_name}"),
                "SUCCESS",
                format!("Unbound service '{svc_name}' from app '{app_name}'"),
            );
            ok_res(
                full_cmd,
                vec![format!(
                    "Unbound service '{svc_name}' from app '{app_name}' ... OK"
                )],
                console,
            )
        }
        "push" => exec_cf_push(
            full_cmd,
            line_no,
            &args[1..],
            topology,
            console,
            diagnostics,
        ),
        "deploy" => {
            let pos = positional_args(&args[1..], &["-e", "-m", "--version-rule"]);
            let archive = pos.first().copied().unwrap_or("mta_archives/app.mtar");
            if let Some(doc) = mta_doc {
                console.push(
                    ConsoleLevel::Info,
                    format!(
                        "Uploading archive '{archive}' to Cloud Foundry runtime on SAP platform..."
                    ),
                );
                simulate_mta_deploy(topology, doc, console);
                CliCommandResult {
                    command: full_cmd.to_owned(),
                    exit_code: 0,
                    output: vec![format!(
                        "Deployed MTA '{}' from '{archive}' successfully.",
                        doc.id.as_deref().unwrap_or("unnamed-mta")
                    )],
                }
            } else {
                err_res(
                    full_cmd,
                    format!(
                        "Cannot simulate 'cf deploy {archive}': no valid mta.yaml found in workspace."
                    ),
                    console,
                )
            }
        }
        "env" => {
            let pos = positional_args(&args[1..], &[]);
            let Some(&app_name) = pos.first() else {
                return err_res(full_cmd, "Usage: cf env <app>".to_owned(), console);
            };
            let vcap_services = topology.generate_vcap_services(Some(app_name));
            let vcap_application = topology.generate_vcap_application(Some(app_name));
            let vcap_svc_str =
                serde_json::to_string_pretty(&vcap_services).unwrap_or_else(|_| "{}".to_owned());
            let vcap_app_str =
                serde_json::to_string_pretty(&vcap_application).unwrap_or_else(|_| "{}".to_owned());
            ok_res(
                full_cmd,
                vec![
                    format!("System-Provided Environment for '{app_name}':"),
                    format!("VCAP_SERVICES:\n{vcap_svc_str}"),
                    format!("VCAP_APPLICATION:\n{vcap_app_str}"),
                ],
                console,
            )
        }
        "routes" => {
            let mut lines = vec![format!(
                "{:<28} {:<34} {:<10} {}",
                "HOST", "DOMAIN", "PATH", "APPS"
            )];
            if let Some(space) = topology.active_space() {
                for r in &space.routes {
                    lines.push(format!(
                        "{:<28} {:<34} {:<10} {}",
                        r.host,
                        r.domain,
                        r.path.as_deref().unwrap_or(""),
                        r.apps.join(", ")
                    ));
                }
            }
            ok_res(full_cmd, lines, console)
        }
        "logs" => {
            let pos = positional_args(&args[1..], &[]);
            let Some(&app_name) = pos.first() else {
                return err_res(
                    full_cmd,
                    "Usage: cf logs <app> --recent".to_owned(),
                    console,
                );
            };
            let Some(app) = topology
                .active_space()
                .and_then(|sp| sp.apps.iter().find(|a| a.name == app_name))
            else {
                return err_res(full_cmd, format!("App '{app_name}' not found."), console);
            };
            let mut lines = vec![format!(
                "Retrieving logs for '{app_name}' (SAP Application Logging service on SAP platform)..."
            )];
            if app.logs.is_empty() {
                lines.push("  (no recent log entries)".to_owned());
            } else {
                lines.extend(app.logs.clone());
            }
            ok_res(full_cmd, lines, console)
        }
        "restart" => {
            let pos = positional_args(&args[1..], &[]);
            let Some(&app_name) = pos.first() else {
                return err_res(full_cmd, "Usage: cf restart <app>".to_owned(), console);
            };
            let found = if let Some(space) = topology.active_space_mut() {
                if let Some(app) = space.apps.iter_mut().find(|a| a.name == app_name) {
                    app.state = "STARTED".to_owned();
                    app.logs.push(format!(
                        "2027-01-01T00:02:00Z [APP/PROC/WEB/0] OUT Restarted '{app_name}' cleanly."
                    ));
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !found {
                return err_res(full_cmd, format!("App '{app_name}' not found."), console);
            }
            topology.record_audit(
                actor,
                "cf.restart",
                app_name,
                "SUCCESS",
                format!("Restarted app '{app_name}'"),
            );
            ok_res(
                full_cmd,
                vec![format!(
                    "Restarted app '{app_name}' ... OK (state: STARTED)"
                )],
                console,
            )
        }
        other => err_res(
            full_cmd,
            format!(
                "Unsupported 'cf' subcommand '{other}'. Run 'cf --help' to list supported commands."
            ),
            console,
        ),
    }
}

fn exec_cf_push(
    full_cmd: &str,
    line_no: usize,
    args: &[String],
    topology: &mut PlatformTopology,
    console: &mut ConsoleBuffer,
    diagnostics: &mut Vec<PlaygroundDiagnostic>,
) -> CliCommandResult {
    // Flag deprecated cf v8 flags with educational diagnostics + QuickFix guidance
    check_deprecated_cf_push_flags(full_cmd, line_no, args, diagnostics, console);

    let pos = positional_args(
        args,
        &[
            "-m",
            "-i",
            "-b",
            "-p",
            "-n",
            "-d",
            "-f",
            "-k",
            "--hostname",
            "--domain",
            "--var",
            "--vars-file",
            "--route",
        ],
    );
    let Some(&app_name) = pos.first() else {
        return err_res(
            full_cmd,
            "Usage: cf push <app> [-m <mem>] [-i <instances>] [-b <buildpack>]".to_owned(),
            console,
        );
    };

    let memory_mb = flag_value(args, &["-m"])
        .and_then(parse_cf_memory_mb)
        .unwrap_or(256);
    let instances = flag_value(args, &["-i"])
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(1);
    let buildpack = flag_value(args, &["-b"])
        .unwrap_or("nodejs_buildpack")
        .to_owned();
    let no_route = args.iter().any(|a| a == "--no-route");
    let region = topology
        .active_subaccount()
        .map(|s| s.region.clone())
        .unwrap_or_else(|| "eu10".to_owned());
    let subdomain = topology
        .active_subaccount()
        .map(|s| s.subdomain.clone())
        .unwrap_or_else(|| "dev-sandbox-eu10".to_owned());
    let host = flag_value(args, &["--hostname", "-n"])
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{subdomain}-{app_name}"));
    let domain = flag_value(args, &["--domain", "-d"])
        .map(str::to_owned)
        .unwrap_or_else(|| format!("cfapps.{region}.hana.ondemand.com"));
    let route_url = format!("{host}.{domain}");
    let actor = topology.target.user.clone();

    if let Some(space) = topology.active_space_mut() {
        let log_line = format!(
            "2027-01-01T00:01:30Z [APP/PROC/WEB/0] OUT Pushed '{app_name}' ({buildpack}, {memory_mb}M) to Cloud Foundry runtime on SAP platform."
        );
        if let Some(existing) = space.apps.iter_mut().find(|a| a.name == app_name) {
            existing.state = "STARTED".to_owned();
            existing.instances = instances;
            existing.memory_mb = memory_mb;
            existing.buildpack = buildpack.clone();
            if !no_route && !existing.routes.contains(&route_url) {
                existing.routes.push(route_url.clone());
            }
            existing.logs.push(log_line);
        } else {
            space.apps.push(CfApp {
                name: app_name.to_owned(),
                state: "STARTED".to_owned(),
                instances,
                memory_mb,
                disk_mb: 1024,
                buildpack: buildpack.clone(),
                routes: if no_route {
                    Vec::new()
                } else {
                    vec![route_url.clone()]
                },
                bound_services: Vec::new(),
                env: BTreeMap::new(),
                logs: vec![log_line],
            });
        }
        if !no_route
            && !space
                .routes
                .iter()
                .any(|r| r.host == host && r.domain == domain)
        {
            space.routes.push(CfRoute {
                host,
                domain,
                path: None,
                apps: vec![app_name.to_owned()],
            });
        }
    }

    topology.record_audit(
        actor,
        "cf.push",
        app_name,
        "SUCCESS",
        format!("Pushed app '{app_name}' ({memory_mb}M, {instances} instance(s))"),
    );

    let route_summary = if no_route {
        "(no route)".to_owned()
    } else {
        format!("https://{route_url}")
    };
    ok_res(
        full_cmd,
        vec![format!(
            "Pushed app '{app_name}' to Cloud Foundry runtime on SAP platform (state: STARTED, memory: {memory_mb}M, route: {route_summary})."
        )],
        console,
    )
}

fn check_deprecated_cf_push_flags(
    full_cmd: &str,
    line_no: usize,
    args: &[String],
    diagnostics: &mut Vec<PlaygroundDiagnostic>,
    console: &mut ConsoleBuffer,
) {
    for arg in args {
        let deprecated: Option<(&str, &str, &str, &str)> = if arg == "--hostname"
            || arg == "-n"
            || arg.starts_with("--hostname=")
        {
            Some((
                "CF_V8_DEPRECATED_HOSTNAME",
                "Flag '--hostname' / '-n' is deprecated in cf CLI v8. Declare routes in manifest.yml or pass '--var route=...' instead.",
                "Replace '--hostname' with manifest.yml routes or '--var'",
                "--var host=",
            ))
        } else if arg == "--no-hostname" {
            Some((
                "CF_V8_DEPRECATED_NO_HOSTNAME",
                "Flag '--no-hostname' is deprecated in cf CLI v8. Configure a domain-level route explicitly in manifest.yml under 'routes:'.",
                "Remove deprecated '--no-hostname' flag",
                "",
            ))
        } else if arg == "--no-route" {
            Some((
                "CF_V8_DEPRECATED_NO_ROUTE",
                "Flag '--no-route' is discouraged in cf CLI v8 workflows when using manifest.yml; declare 'no-route: true' inside manifest.yml for reproducible deployments.",
                "Move '--no-route' into manifest.yml ('no-route: true')",
                "",
            ))
        } else if arg == "--domain" || arg == "-d" || arg.starts_with("--domain=") {
            Some((
                "CF_V8_DEPRECATED_DOMAIN",
                "Flag '--domain' / '-d' is deprecated in cf CLI v8. Configure 'routes:' in manifest.yml instead.",
                "Remove deprecated '--domain' flag",
                "",
            ))
        } else {
            None
        };

        if let Some((code, message, fix_title, replacement)) = deprecated {
            let col = full_cmd.find(arg.as_str()).map(|i| i + 1).unwrap_or(1);
            console.push(ConsoleLevel::Warn, format!("[{code}] {message}"));
            diagnostics.push(PlaygroundDiagnostic {
                code: code.to_owned(),
                severity: DiagnosticSeverity::Warning,
                message: message.to_owned(),
                file: "cli".to_owned(),
                line: line_no,
                column: col,
                end_line: Some(line_no),
                end_column: Some(col + arg.len()),
                quick_fix: Some(QuickFix {
                    title: fix_title.to_owned(),
                    edits: vec![TextEdit {
                        file: "cli".to_owned(),
                        start_line: line_no,
                        start_col: col,
                        end_line: line_no,
                        end_col: col + arg.len(),
                        replacement: replacement.to_owned(),
                    }],
                }),
            });
        }
    }
}

fn exec_mbt(
    full_cmd: &str,
    args: &[String],
    mta_doc: Option<&MtaDocument>,
    console: &mut ConsoleBuffer,
) -> CliCommandResult {
    if args.first().map(String::as_str) != Some("build") {
        return err_res(
            full_cmd,
            "Supported mbt command: 'mbt build'".to_owned(),
            console,
        );
    }
    let Some(doc) = mta_doc else {
        return err_res(
            full_cmd,
            "Cannot run 'mbt build': no valid mta.yaml found in workspace.".to_owned(),
            console,
        );
    };
    let id = doc.id.as_deref().unwrap_or("unnamed-mta");
    let version = doc.version.as_deref().unwrap_or("0.0.1");
    let archive = format!("mta_archives/{id}_{version}.mtar");
    let mut lines = vec![format!(
        "INFO generating the Makefile from mta.yaml for '{id}' v{version}..."
    )];
    for m in &doc.modules {
        lines.push(format!(
            "INFO building module '{}' (type: {}, path: {})...",
            m.name,
            m.module_type,
            m.path.as_deref().unwrap_or(".")
        ));
    }
    lines.push(format!("INFO the MTA archive was generated at: {archive}"));
    ok_res(full_cmd, lines, console)
}

fn parse_cf_memory_mb(raw: &str) -> Option<u32> {
    let upper = raw.trim().to_ascii_uppercase();
    if let Some(n) = upper.strip_suffix("GB").or_else(|| upper.strip_suffix('G')) {
        n.trim().parse::<u32>().ok().map(|v| v * 1024)
    } else if let Some(n) = upper.strip_suffix("MB").or_else(|| upper.strip_suffix('M')) {
        n.trim().parse::<u32>().ok()
    } else {
        upper.parse::<u32>().ok()
    }
}
