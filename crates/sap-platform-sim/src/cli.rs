//! Interactive `btp`, `cf`, `mbt`, `curl`, `jq`, `kubectl`, `hana-cli`, `aem`, and shell
//! builtin CLI parser & stateful session executor mutating the live in-memory
//! **SAP Business AI Platform** topology and Advanced Event Mesh broker.

use crate::cis_api::{exec_curl_cli, subaccount_to_cis_json};
use crate::destinations::merge_workspace_destinations;
use crate::event_broker::{EventBroker, exec_aem_cli};
use crate::hana_cli::exec_hana_cli;
use crate::jq::run_jq_cli;
use crate::kyma::exec_kubectl_cli;
use crate::mta::{MtaDocument, MtaGraph, parse_and_analyze_mta, simulate_mta_deploy};
use crate::topology::{
    AuditLogEntry, CfApp, CfOrg, CfRoute, CfServiceBinding, CfServiceInstance, CfSpace,
    Entitlement, PlatformTopology, Subaccount, default_topology, service_display_name,
};
use sap_playground_core::diagnostics::ConsoleBuffer;
use sap_playground_core::{
    CloudEvent, ConsoleLevel, DiagnosticSeverity, PlaygroundDiagnostic, QuickFix, RuntimeContext,
    TextEdit, WorkspaceFile, validate_workspace,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliCommandResult {
    pub command: String,
    pub exit_code: i32,
    pub output: Vec<String>,
}

/// Styled terminal output line for interactive CLI sessions.
/// `ansi_kind` is one of: `"cmd"`, `"info"`, `"success"`, `"warn"`, `"error"`, `"dim"`, `"json"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliOutputLine {
    pub text: String,
    pub ansi_kind: String,
}

impl CliOutputLine {
    pub fn new(ansi_kind: &str, text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ansi_kind: ansi_kind.to_owned(),
        }
    }
}

/// Serializable result returned by [`run_cli_session`] and [`PlatformCliSession::snapshot`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliSessionResult {
    pub ok: bool,
    pub cwd: String,
    pub prompt: String,
    pub lines: Vec<CliOutputLine>,
    pub completions: Vec<String>,
    pub topology: PlatformTopology,
    pub vcap_services: Value,
    pub vcap_application: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mta_graph: Option<MtaGraph>,
    pub events: Vec<CloudEvent>,
    pub audit_log: Vec<AuditLogEntry>,
}

/// Stateful interactive terminal session holding one live [`PlatformTopology`] and [`EventBroker`].
#[derive(Debug, Clone)]
pub struct PlatformCliSession {
    pub cwd: String,
    pub topology: PlatformTopology,
    pub broker: EventBroker,
    pub files: Vec<WorkspaceFile>,
    pub mta_doc: Option<MtaDocument>,
    pub mta_graph: Option<MtaGraph>,
    pub diagnostics: Vec<PlaygroundDiagnostic>,
}

impl PlatformCliSession {
    /// Initializes a new stateful CLI session seeded with the default SAP Business AI Platform
    /// sandbox topology, workspace `destinations.json`, and optional `mta.yaml`.
    pub fn new(files: &[WorkspaceFile], ctx: &RuntimeContext) -> Self {
        let mut topology = default_topology();
        topology.target.user = ctx.effective_user().to_owned();
        let mut diagnostics = Vec::new();

        if validate_workspace(files).is_ok() {
            merge_workspace_destinations(files, &mut topology, &mut diagnostics);
        }

        let mut mta_doc = None;
        let mut mta_graph = None;
        if let Some(file) =
            find_ws_file(files, "mta.yaml").or_else(|| find_ws_file(files, "mta.yml"))
        {
            let (doc, graph) = parse_and_analyze_mta(&file.name, &file.content);
            diagnostics.extend(graph.diagnostics.clone());
            mta_doc = doc;
            mta_graph = Some(graph);
        }

        Self {
            cwd: "/workspace".to_owned(),
            topology,
            broker: EventBroker::default(),
            files: files.to_vec(),
            mta_doc,
            mta_graph,
            diagnostics,
        }
    }

    /// Formats the active interactive shell prompt.
    pub fn prompt(&self) -> String {
        let user = self
            .topology
            .target
            .user
            .split('@')
            .next()
            .unwrap_or("developer");
        let sub = &self.topology.target.subaccount_id;
        format!("{user}@{sub}:{}$", self.cwd)
    }

    /// Executes a single command line (supporting `&&` chaining and `|` pipelines) against this session.
    pub fn exec(&mut self, command: &str) -> (bool, Vec<CliOutputLine>) {
        let trimmed = command.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return (true, Vec::new());
        }
        if trimmed == "clear" {
            return (true, Vec::new());
        }

        let mut console = ConsoleBuffer::default();
        let mut out_lines = vec![CliOutputLine::new("cmd", format!("$ {trimmed}"))];
        let mut overall_ok = true;

        for raw_line in trimmed.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line == "clear" {
                out_lines.clear();
                continue;
            }
            let outcome = execute_line_with_chains(
                line,
                1,
                &self.files,
                &mut self.topology,
                &mut self.broker,
                self.mta_doc.as_ref(),
                &self.cwd,
                &mut console,
                &mut self.diagnostics,
            );
            if outcome.cleared {
                out_lines.clear();
                continue;
            }
            let kind = if outcome.exit_code != 0 {
                overall_ok = false;
                "error"
            } else if outcome.is_json {
                "json"
            } else if outcome.is_success {
                "success"
            } else {
                "info"
            };
            for text in outcome.output {
                let line_kind = classify_line_kind(kind, &text);
                out_lines.push(CliOutputLine::new(line_kind, text));
            }
        }

        (overall_ok, out_lines)
    }

    /// Computes Tab auto-completions for `prefix` against the current session state.
    pub fn complete(&self, prefix: &str) -> Vec<String> {
        complete_command(prefix, &self.files, &self.topology)
    }

    /// Produces a serializable [`CliSessionResult`] snapshot.
    pub fn snapshot(
        &self,
        ok: bool,
        lines: Vec<CliOutputLine>,
        completions: Vec<String>,
    ) -> CliSessionResult {
        CliSessionResult {
            ok,
            cwd: self.cwd.clone(),
            prompt: self.prompt(),
            lines,
            completions,
            topology: self.topology.clone(),
            vcap_services: self.topology.generate_vcap_services(None),
            vcap_application: self.topology.generate_vcap_application(None),
            mta_graph: self.mta_graph.clone(),
            events: self.broker.published_events.clone(),
            audit_log: self.topology.audit_log.clone(),
        }
    }
}

/// Stateless replay wrapper: replays `history`, executes optional `command`, and computes
/// optional Tab `complete_prefix` completions against one live [`PlatformCliSession`].
pub fn run_cli_session(
    files: &[WorkspaceFile],
    history: &[String],
    command: Option<&str>,
    complete_prefix: Option<&str>,
    ctx: &RuntimeContext,
) -> CliSessionResult {
    let mut session = PlatformCliSession::new(files, ctx);
    for past_cmd in history {
        let _ = session.exec(past_cmd);
    }

    let (ok, lines) = match command {
        Some(cmd) if !cmd.trim().is_empty() => session.exec(cmd),
        _ => (true, Vec::new()),
    };

    let completions = complete_prefix
        .map(|p| session.complete(p))
        .unwrap_or_default();

    session.snapshot(ok, lines, completions)
}

fn classify_line_kind<'a>(default_kind: &'a str, text: &str) -> &'a str {
    if default_kind == "error" || default_kind == "json" {
        return default_kind;
    }
    if text.starts_with("[CF_V8_DEPRECATED") || text.starts_with("warning:") {
        return "warn";
    }
    if text.starts_with("  ") && !text.trim_start().starts_with("->") {
        return default_kind;
    }
    if text.ends_with("... OK")
        || text.starts_with("Created ")
        || text.starts_with("Assigned ")
        || text.starts_with("Published ")
        || text.starts_with("Subscribed ")
        || text.starts_with("Pushed ")
        || text.starts_with("Bound ")
        || text.starts_with("Deployed ")
        || text.starts_with("Authentication successful")
        || text.ends_with(" created")
        || text.ends_with(" configured")
        || text.ends_with(" deleted")
    {
        return "success";
    }
    if text.starts_with('(') && text.ends_with(')') {
        return "dim";
    }
    default_kind
}

/// Computes context-aware Tab auto-completions for `prefix`.
pub fn complete_command(
    prefix: &str,
    files: &[WorkspaceFile],
    topology: &PlatformTopology,
) -> Vec<String> {
    let top_level = [
        "aem", "btp", "cat", "cf", "clear", "curl", "echo", "env", "hana-cli", "help", "jq",
        "kubectl", "ls", "mbt", "pwd",
    ];

    // If completing after a pipe `|` or chain `&&`, complete the rightmost segment and re-attach prefix.
    if let Some((before, seg)) = split_last_operator(prefix) {
        let seg_trimmed_start = seg.trim_start();
        let leading_ws = &seg[..seg.len() - seg_trimmed_start.len()];
        let sub_completions =
            complete_single_segment(seg_trimmed_start, files, topology, &top_level);
        return sub_completions
            .into_iter()
            .map(|c| format!("{before}{leading_ws}{c}"))
            .collect();
    }

    complete_single_segment(prefix, files, topology, &top_level)
}

fn split_last_operator(input: &str) -> Option<(&str, &str)> {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut last_split: Option<usize> = None;
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && !in_single {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
        } else if b == b'"' && !in_single {
            in_double = !in_double;
        } else if !in_single && !in_double {
            if b == b'|' {
                last_split = Some(i + 1);
            } else if b == b'&' && bytes.get(i + 1) == Some(&b'&') {
                last_split = Some(i + 2);
                i += 1;
            }
        }
        i += 1;
    }

    last_split.map(|pos| (&input[..pos], &input[pos..]))
}

fn complete_single_segment(
    prefix: &str,
    files: &[WorkspaceFile],
    topology: &PlatformTopology,
    top_level: &[&str],
) -> Vec<String> {
    let trailing_space = prefix.ends_with(char::is_whitespace);
    let tokens = split_shell_args(prefix);

    if tokens.is_empty() {
        return top_level.iter().map(|s| (*s).to_owned()).collect();
    }

    let (cmd_prefix, current_word, prev_tokens): (String, String, Vec<String>) = if trailing_space {
        (prefix.to_owned(), String::new(), tokens)
    } else {
        let last = tokens.last().cloned().unwrap_or_default();
        let base_len = prefix.len().saturating_sub(last.len());
        (
            prefix[..base_len].to_owned(),
            last,
            tokens[..tokens.len().saturating_sub(1)].to_vec(),
        )
    };

    let candidates: Vec<String> = if prev_tokens.is_empty() {
        top_level.iter().map(|s| (*s).to_owned()).collect()
    } else {
        let cmd = prev_tokens[0].as_str();
        let prev = prev_tokens.last().map(String::as_str).unwrap_or("");
        match cmd {
            "btp" => complete_btp_tokens(&prev_tokens, prev, topology),
            "cf" => complete_cf_tokens(&prev_tokens, prev, topology),
            "mbt" => vec!["build".to_owned()],
            "kubectl" => complete_kubectl_tokens(&prev_tokens, prev, files, topology),
            "hana-cli" => complete_hana_tokens(&prev_tokens),
            "aem" => complete_aem_tokens(&prev_tokens),
            "curl" => complete_curl_tokens(prev, topology),
            "jq" => vec![
                "-r".to_owned(),
                "-c".to_owned(),
                "'.'".to_owned(),
                "'.subaccounts[] | .displayName'".to_owned(),
                "'length'".to_owned(),
            ],
            "cat" => files.iter().map(|f| f.name.clone()).collect(),
            _ => Vec::new(),
        }
    };

    let needle = current_word.to_ascii_lowercase();
    let mut matches: Vec<String> = candidates
        .into_iter()
        .filter(|c| c.to_ascii_lowercase().starts_with(&needle))
        .map(|c| format!("{cmd_prefix}{c}"))
        .collect();
    matches.sort();
    matches.dedup();
    matches
}

fn complete_btp_tokens(
    prev_tokens: &[String],
    prev: &str,
    topology: &PlatformTopology,
) -> Vec<String> {
    if prev == "--format" || prev == "-f" {
        return vec!["json".to_owned()];
    }
    if prev == "--subaccount"
        || prev == "-sa"
        || prev == "--to-subaccount"
        || prev == "--for-subaccount"
    {
        return topology.subaccounts.iter().map(|s| s.id.clone()).collect();
    }
    if prev == "--for-service" || prev == "--offering-name" {
        return vec![
            "hana".to_owned(),
            "xsuaa".to_owned(),
            "destination".to_owned(),
            "postgresql-db".to_owned(),
            "objectstore".to_owned(),
            "application-logs".to_owned(),
            "event-mesh".to_owned(),
        ];
    }
    let non_flag_sub: Vec<&str> = prev_tokens[1..]
        .iter()
        .filter(|t| !t.starts_with('-') && t.as_str() != "json")
        .map(String::as_str)
        .collect();
    match non_flag_sub.as_slice() {
        [] => vec![
            "--format".to_owned(),
            "assign".to_owned(),
            "create".to_owned(),
            "get".to_owned(),
            "list".to_owned(),
            "login".to_owned(),
            "target".to_owned(),
        ],
        ["get"] => vec![
            "accounts/global-account".to_owned(),
            "accounts/subaccount".to_owned(),
        ],
        ["list"] => vec![
            "accounts/entitlement".to_owned(),
            "accounts/subaccount".to_owned(),
            "services/instance".to_owned(),
        ],
        ["create"] => vec![
            "accounts/subaccount".to_owned(),
            "services/instance".to_owned(),
        ],
        ["assign"] => vec!["accounts/entitlement".to_owned()],
        ["target"] => vec!["--global-account".to_owned(), "--subaccount".to_owned()],
        ["login"] => vec!["--user".to_owned(), "--subdomain".to_owned()],
        _ => vec![
            "--display-name".to_owned(),
            "--region".to_owned(),
            "--subdomain".to_owned(),
            "--format".to_owned(),
        ],
    }
}

fn complete_cf_tokens(
    prev_tokens: &[String],
    _prev: &str,
    topology: &PlatformTopology,
) -> Vec<String> {
    if prev_tokens.len() == 1 {
        return vec![
            "apps".to_owned(),
            "bind-service".to_owned(),
            "create-service".to_owned(),
            "delete-service".to_owned(),
            "deploy".to_owned(),
            "env".to_owned(),
            "login".to_owned(),
            "logs".to_owned(),
            "push".to_owned(),
            "restart".to_owned(),
            "routes".to_owned(),
            "services".to_owned(),
            "target".to_owned(),
            "unbind-service".to_owned(),
        ];
    }
    let sub = prev_tokens[1].as_str();
    let app_names = || -> Vec<String> {
        topology
            .active_space()
            .map(|sp| sp.apps.iter().map(|a| a.name.clone()).collect())
            .unwrap_or_default()
    };
    let svc_names = || -> Vec<String> {
        topology
            .active_space()
            .map(|sp| {
                sp.service_instances
                    .iter()
                    .map(|s| s.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    };

    match sub {
        "env" | "logs" | "restart" | "push" => app_names(),
        "delete-service" | "ds" => svc_names(),
        "bind-service" | "bs" | "unbind-service" | "us" => {
            if prev_tokens.len() == 2 {
                app_names()
            } else {
                svc_names()
            }
        }
        "create-service" | "cs" => vec![
            "application-logs".to_owned(),
            "destination".to_owned(),
            "event-mesh".to_owned(),
            "hana".to_owned(),
            "objectstore".to_owned(),
            "postgresql-db".to_owned(),
            "xsuaa".to_owned(),
        ],
        _ => Vec::new(),
    }
}

fn complete_kubectl_tokens(
    prev_tokens: &[String],
    prev: &str,
    files: &[WorkspaceFile],
    topology: &PlatformTopology,
) -> Vec<String> {
    if prev == "-f" || prev == "--filename" {
        return files
            .iter()
            .filter(|f| f.name.ends_with(".yaml") || f.name.ends_with(".yml"))
            .map(|f| f.name.clone())
            .collect();
    }
    if prev == "-n" || prev == "--namespace" {
        return topology
            .active_subaccount()
            .map(|s| s.kyma_namespaces.iter().map(|n| n.name.clone()).collect())
            .unwrap_or_else(|| vec!["default".to_owned()]);
    }
    if prev == "-o" || prev == "--output" {
        return vec!["json".to_owned()];
    }
    if prev_tokens.len() == 1 {
        return vec![
            "apply".to_owned(),
            "delete".to_owned(),
            "describe".to_owned(),
            "get".to_owned(),
            "logs".to_owned(),
        ];
    }
    match prev_tokens[1].as_str() {
        "get" | "describe" | "delete" if prev_tokens.len() == 2 => vec![
            "apirules".to_owned(),
            "deployments".to_owned(),
            "namespaces".to_owned(),
            "pods".to_owned(),
            "servicebindings".to_owned(),
            "services".to_owned(),
        ],
        "apply" => vec!["-f".to_owned(), "-n".to_owned()],
        "logs" => topology
            .active_subaccount()
            .map(|s| {
                s.kyma_namespaces
                    .iter()
                    .flat_map(|ns| ns.deployments.iter().map(|d| d.name.clone()))
                    .collect()
            })
            .unwrap_or_default(),
        _ => {
            let mut out = vec!["-n".to_owned(), "-o".to_owned()];
            if let Some(sub) = topology.active_subaccount() {
                for ns in &sub.kyma_namespaces {
                    out.extend(ns.deployments.iter().map(|d| d.name.clone()));
                    out.extend(ns.api_rules.iter().map(|r| r.name.clone()));
                    out.extend(ns.services.iter().map(|s| s.name.clone()));
                }
            }
            out
        }
    }
}

fn complete_hana_tokens(prev_tokens: &[String]) -> Vec<String> {
    if prev_tokens.len() == 1 {
        return vec![
            "inspectTable".to_owned(),
            "querySimple".to_owned(),
            "status".to_owned(),
            "tables".to_owned(),
            "version".to_owned(),
        ];
    }
    if prev_tokens[1].eq_ignore_ascii_case("inspectTable") {
        return vec![
            "/DMO/CARRIER".to_owned(),
            "/DMO/FLIGHT".to_owned(),
            "/DMO/TRAVEL".to_owned(),
            "Authors".to_owned(),
            "Books".to_owned(),
            "Orders".to_owned(),
            "SAP_DOCS_VECTORS".to_owned(),
        ];
    }
    Vec::new()
}

fn complete_aem_tokens(prev_tokens: &[String]) -> Vec<String> {
    if prev_tokens.len() == 1 {
        return vec![
            "events".to_owned(),
            "publish".to_owned(),
            "queues".to_owned(),
            "subscribe".to_owned(),
        ];
    }
    match prev_tokens[1].as_str() {
        "publish" if prev_tokens.len() == 2 => vec![
            "sap/s4/order/created".to_owned(),
            "sap/s4/order/updated".to_owned(),
            "sap/bookshop/order/created/v1".to_owned(),
        ],
        "subscribe" if prev_tokens.len() == 2 => {
            vec![
                "ai-q".to_owned(),
                "orders-q".to_owned(),
                "ai-grounding-q".to_owned(),
            ]
        }
        "subscribe" if prev_tokens.len() == 3 => {
            vec!["sap/s4/>".to_owned(), "sap/s4/order/*".to_owned()]
        }
        _ => Vec::new(),
    }
}

fn complete_curl_tokens(prev: &str, topology: &PlatformTopology) -> Vec<String> {
    if prev == "-X" || prev == "--request" {
        return vec!["GET".to_owned(), "POST".to_owned(), "DELETE".to_owned()];
    }
    let mut urls = vec![
        "-s".to_owned(),
        "-i".to_owned(),
        "-X".to_owned(),
        "-H".to_owned(),
        "-d".to_owned(),
        "https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/globalAccount"
            .to_owned(),
        "https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/subaccounts".to_owned(),
        "https://entitlements-service.cfapps.eu10.hana.ondemand.com/entitlements/v1/assignments"
            .to_owned(),
        "https://accounts-service.cfapps.eu10.hana.ondemand.com/oauth/token".to_owned(),
    ];
    for s in &topology.subaccounts {
        urls.push(format!(
            "https://accounts-service.cfapps.eu10.hana.ondemand.com/accounts/v1/subaccounts/{}",
            s.guid()
        ));
    }
    urls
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

/// Splits a command line on unquoted `&&` operators (ignoring trailing `#` comments).
fn split_shell_chain(line: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            current.push(ch);
            escaped = false;
            i += 1;
            continue;
        }
        if ch == '\\' && !in_single {
            current.push(ch);
            escaped = true;
            i += 1;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            current.push(ch);
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            current.push(ch);
            i += 1;
            continue;
        }
        if ch == '#' && !in_single && !in_double && (i == 0 || chars[i - 1].is_whitespace()) {
            break;
        }
        if ch == '&' && !in_single && !in_double && chars.get(i + 1) == Some(&'&') {
            let trimmed = current.trim().to_owned();
            if !trimmed.is_empty() {
                segments.push(trimmed);
            }
            current.clear();
            i += 2;
            continue;
        }
        current.push(ch);
        i += 1;
    }

    let trimmed = current.trim().to_owned();
    if !trimmed.is_empty() {
        segments.push(trimmed);
    }
    segments
}

/// Splits a single chain segment on unquoted `|` pipeline operators.
fn split_shell_pipeline(segment: &str) -> Vec<String> {
    let mut stages = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let chars: Vec<char> = segment.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            current.push(ch);
            escaped = false;
            i += 1;
            continue;
        }
        if ch == '\\' && !in_single {
            current.push(ch);
            escaped = true;
            i += 1;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            current.push(ch);
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            current.push(ch);
            i += 1;
            continue;
        }
        if ch == '|' && !in_single && !in_double && chars.get(i + 1) != Some(&'|') {
            let trimmed = current.trim().to_owned();
            if !trimmed.is_empty() {
                stages.push(trimmed);
            }
            current.clear();
            i += 1;
            continue;
        }
        current.push(ch);
        i += 1;
    }

    let trimmed = current.trim().to_owned();
    if !trimmed.is_empty() {
        stages.push(trimmed);
    }
    stages
}

struct LineExecOutcome {
    exit_code: i32,
    output: Vec<String>,
    is_json: bool,
    is_success: bool,
    cleared: bool,
}

/// Executes a sequence of CLI command lines (`btp`, `cf`, `mbt`, `curl`, `jq`, `kubectl`,
/// `hana-cli`, `aem`, plus shell pipelines/chaining and builtins) against `topology`.
pub fn execute_cli_commands(
    commands: &[String],
    files: &[WorkspaceFile],
    topology: &mut PlatformTopology,
    mta_doc: Option<&MtaDocument>,
    console: &mut ConsoleBuffer,
    diagnostics: &mut Vec<PlaygroundDiagnostic>,
) -> Vec<CliCommandResult> {
    let mut results = Vec::new();
    let mut line_no = 0usize;
    let mut broker = EventBroker::default();

    for raw_block in commands {
        for raw_line in raw_block.lines() {
            line_no += 1;
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if split_shell_args(trimmed).is_empty() {
                continue;
            }

            console.push(ConsoleLevel::Info, format!("$ {trimmed}"));

            let outcome = execute_line_with_chains(
                trimmed,
                line_no,
                files,
                topology,
                &mut broker,
                mta_doc,
                "/workspace",
                console,
                diagnostics,
            );
            for line in &outcome.output {
                let level = if outcome.exit_code == 0 {
                    ConsoleLevel::Info
                } else {
                    ConsoleLevel::Error
                };
                console.push(level, line);
            }
            results.push(CliCommandResult {
                command: trimmed.to_owned(),
                exit_code: outcome.exit_code,
                output: outcome.output,
            });
        }
    }

    results
}

#[allow(clippy::too_many_arguments)]
fn execute_line_with_chains(
    full_line: &str,
    line_no: usize,
    files: &[WorkspaceFile],
    topology: &mut PlatformTopology,
    broker: &mut EventBroker,
    mta_doc: Option<&MtaDocument>,
    cwd: &str,
    console: &mut ConsoleBuffer,
    diagnostics: &mut Vec<PlaygroundDiagnostic>,
) -> LineExecOutcome {
    let chain = split_shell_chain(full_line);
    if chain.is_empty() {
        return LineExecOutcome {
            exit_code: 0,
            output: Vec::new(),
            is_json: false,
            is_success: false,
            cleared: false,
        };
    }

    let mut combined_output = Vec::new();
    let mut last_exit = 0;
    let mut last_is_json = false;
    let mut last_is_success = false;
    let mut cleared = false;

    for segment in &chain {
        let seg_outcome = execute_pipeline(
            segment,
            line_no,
            files,
            topology,
            broker,
            mta_doc,
            cwd,
            console,
            diagnostics,
        );
        if seg_outcome.cleared {
            combined_output.clear();
            cleared = true;
            continue;
        }
        cleared = false;
        last_exit = seg_outcome.exit_code;
        last_is_json = seg_outcome.is_json;
        last_is_success = seg_outcome.is_success;
        combined_output.extend(seg_outcome.output);
        if last_exit != 0 {
            break;
        }
    }

    LineExecOutcome {
        exit_code: last_exit,
        output: combined_output,
        is_json: last_is_json && chain.len() == 1,
        is_success: last_is_success,
        cleared,
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_pipeline(
    segment: &str,
    line_no: usize,
    files: &[WorkspaceFile],
    topology: &mut PlatformTopology,
    broker: &mut EventBroker,
    mta_doc: Option<&MtaDocument>,
    cwd: &str,
    console: &mut ConsoleBuffer,
    diagnostics: &mut Vec<PlaygroundDiagnostic>,
) -> LineExecOutcome {
    let stages = split_shell_pipeline(segment);
    let mut stdin_buf: Option<String> = None;
    let mut last = LineExecOutcome {
        exit_code: 0,
        output: Vec::new(),
        is_json: false,
        is_success: false,
        cleared: false,
    };

    for stage in stages {
        let args = split_shell_args(&stage);
        if args.is_empty() {
            continue;
        }
        let outcome = execute_single_command(
            &stage,
            line_no,
            &args,
            stdin_buf.as_deref(),
            files,
            topology,
            broker,
            mta_doc,
            cwd,
            console,
            diagnostics,
        );
        if outcome.exit_code != 0 {
            return outcome;
        }
        stdin_buf = Some(outcome.output.join("\n"));
        last = outcome;
    }

    last
}

#[allow(clippy::too_many_arguments)]
fn execute_single_command(
    full_cmd: &str,
    line_no: usize,
    args: &[String],
    stdin: Option<&str>,
    files: &[WorkspaceFile],
    topology: &mut PlatformTopology,
    broker: &mut EventBroker,
    mta_doc: Option<&MtaDocument>,
    cwd: &str,
    console: &mut ConsoleBuffer,
    diagnostics: &mut Vec<PlaygroundDiagnostic>,
) -> LineExecOutcome {
    let mut sink = ConsoleBuffer::default();
    match args[0].as_str() {
        "btp" => {
            let (exit_code, output, is_json) = exec_btp(&args[1..], topology);
            LineExecOutcome {
                exit_code,
                output,
                is_json,
                is_success: exit_code == 0 && !is_json,
                cleared: false,
            }
        }
        "cf" => {
            let res = exec_cf(
                full_cmd,
                line_no,
                &args[1..],
                topology,
                mta_doc,
                console,
                diagnostics,
            );
            LineExecOutcome {
                exit_code: res.exit_code,
                output: res.output,
                is_json: false,
                is_success: res.exit_code == 0,
                cleared: false,
            }
        }
        "mbt" => {
            let res = exec_mbt(full_cmd, &args[1..], mta_doc, &mut sink);
            LineExecOutcome {
                exit_code: res.exit_code,
                output: res.output,
                is_json: false,
                is_success: res.exit_code == 0,
                cleared: false,
            }
        }
        "curl" => {
            let (exit_code, output, is_json) = exec_curl_cli(&args[1..], files, topology);
            LineExecOutcome {
                exit_code,
                output,
                is_json,
                is_success: false,
                cleared: false,
            }
        }
        "jq" => {
            let input_str = stdin.unwrap_or("");
            match run_jq_cli(&args[1..], input_str) {
                Ok(lines) => {
                    let is_raw = args[1..].iter().any(|a| a == "-r" || a == "--raw-output");
                    LineExecOutcome {
                        exit_code: 0,
                        output: lines,
                        is_json: !is_raw,
                        is_success: false,
                        cleared: false,
                    }
                }
                Err(err) => LineExecOutcome {
                    exit_code: 1,
                    output: vec![err],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                },
            }
        }
        "kubectl" => {
            let (exit_code, output, is_json) = exec_kubectl_cli(&args[1..], files, topology);
            LineExecOutcome {
                exit_code,
                output,
                is_json,
                is_success: exit_code == 0 && !is_json,
                cleared: false,
            }
        }
        "hana-cli" => {
            let (exit_code, output, is_json) = exec_hana_cli(&args[1..], topology);
            LineExecOutcome {
                exit_code,
                output,
                is_json,
                is_success: false,
                cleared: false,
            }
        }
        "aem" => {
            let (exit_code, output, is_json) = exec_aem_cli(&args[1..], broker, topology);
            LineExecOutcome {
                exit_code,
                output,
                is_json,
                is_success: exit_code == 0 && !is_json,
                cleared: false,
            }
        }
        "ls" => {
            let mut names: Vec<String> = files.iter().map(|f| f.name.clone()).collect();
            names.sort();
            let output = if names.is_empty() {
                vec!["(no workspace files)".to_owned()]
            } else {
                names
            };
            LineExecOutcome {
                exit_code: 0,
                output,
                is_json: false,
                is_success: false,
                cleared: false,
            }
        }
        "cat" => {
            if let Some(file_arg) = args.get(1) {
                if let Some(ws) = find_ws_file(files, file_arg) {
                    LineExecOutcome {
                        exit_code: 0,
                        output: ws.content.lines().map(str::to_owned).collect(),
                        is_json: ws.name.ends_with(".json"),
                        is_success: false,
                        cleared: false,
                    }
                } else {
                    LineExecOutcome {
                        exit_code: 1,
                        output: vec![format!("cat: {file_arg}: No such workspace file")],
                        is_json: false,
                        is_success: false,
                        cleared: false,
                    }
                }
            } else if let Some(piped) = stdin {
                LineExecOutcome {
                    exit_code: 0,
                    output: piped.lines().map(str::to_owned).collect(),
                    is_json: false,
                    is_success: false,
                    cleared: false,
                }
            } else {
                LineExecOutcome {
                    exit_code: 1,
                    output: vec!["Usage: cat <workspace-file>".to_owned()],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                }
            }
        }
        "env" => {
            let vcap_svc = serde_json::to_string(&topology.generate_vcap_services(None))
                .unwrap_or_else(|_| "{}".to_owned());
            let vcap_app = serde_json::to_string(&topology.generate_vcap_application(None))
                .unwrap_or_else(|_| "{}".to_owned());
            LineExecOutcome {
                exit_code: 0,
                output: vec![
                    format!("USER={}", topology.target.user),
                    format!("PWD={cwd}"),
                    "PLATFORM=SAP Business AI Platform".to_owned(),
                    format!("GLOBAL_ACCOUNT={}", topology.global_account.id),
                    format!("SUBACCOUNT={}", topology.target.subaccount_id),
                    format!("CF_ORG={}", topology.target.cf_org),
                    format!("CF_SPACE={}", topology.target.cf_space),
                    format!("VCAP_SERVICES={vcap_svc}"),
                    format!("VCAP_APPLICATION={vcap_app}"),
                ],
                is_json: false,
                is_success: false,
                cleared: false,
            }
        }
        "echo" => {
            let text = args[1..]
                .iter()
                .map(|tok| expand_env_vars(tok, topology, cwd))
                .collect::<Vec<_>>()
                .join(" ");
            LineExecOutcome {
                exit_code: 0,
                output: vec![text],
                is_json: false,
                is_success: false,
                cleared: false,
            }
        }
        "pwd" => LineExecOutcome {
            exit_code: 0,
            output: vec![cwd.to_owned()],
            is_json: false,
            is_success: false,
            cleared: false,
        },
        "clear" => LineExecOutcome {
            exit_code: 0,
            output: Vec::new(),
            is_json: false,
            is_success: false,
            cleared: true,
        },
        "help" => LineExecOutcome {
            exit_code: 0,
            output: vec![
                "SAP Business AI Platform Interactive CLI Sandbox".to_owned(),
                "Supported CLIs:".to_owned(),
                "  btp       SAP Business AI Platform account & entitlement CLI (supports --format json)".to_owned(),
                "  cf        Cloud Foundry runtime on SAP platform CLI (apps, services, push, deploy, env)".to_owned(),
                "  mbt       Multi-Target Application Build Tool (mbt build)".to_owned(),
                "  curl      SAP Cloud Management service on SAP platform REST API emulator".to_owned(),
                "  jq        Pure-Rust JSON filter evaluator (pipeable: cmd | jq -r '...')".to_owned(),
                "  kubectl   Kyma runtime on SAP platform CLI (get, apply -f, describe, logs, delete)".to_owned(),
                "  hana-cli  SAP HANA Cloud CLI (version, status, tables, inspectTable, querySimple)".to_owned(),
                "  aem       SAP Integration Suite, advanced event mesh CLI (queues, subscribe, publish)".to_owned(),
                "Shell builtins: ls, cat, env, echo, pwd, clear, help (supports | pipelines and && chaining)".to_owned(),
            ],
            is_json: false,
            is_success: false,
            cleared: false,
        },
        other => LineExecOutcome {
            exit_code: 1,
            output: vec![format!(
                "Unknown command '{other}'. Supported CLIs in SAP Business AI Platform sandbox: btp, cf, mbt, curl, jq, kubectl, hana-cli, aem (run 'help' for details)."
            )],
            is_json: false,
            is_success: false,
            cleared: false,
        },
    }
}

fn expand_env_vars(token: &str, topology: &PlatformTopology, cwd: &str) -> String {
    token
        .replace("$USER", &topology.target.user)
        .replace("$PWD", cwd)
        .replace("$SUBACCOUNT", &topology.target.subaccount_id)
        .replace("$GLOBAL_ACCOUNT", &topology.global_account.id)
        .replace("$CF_ORG", &topology.target.cf_org)
        .replace("$CF_SPACE", &topology.target.cf_space)
}

fn find_ws_file<'a>(files: &'a [WorkspaceFile], target: &str) -> Option<&'a WorkspaceFile> {
    let norm = target.trim_start_matches("./").to_ascii_lowercase();
    let slash_target = format!("/{norm}");
    files.iter().find(|f| {
        let lower = f.name.to_ascii_lowercase();
        lower == norm || lower.ends_with(&slash_target)
    })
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

fn ok_res(cmd: &str, lines: Vec<String>) -> CliCommandResult {
    CliCommandResult {
        command: cmd.to_owned(),
        exit_code: 0,
        output: lines,
    }
}

fn err_res(cmd: &str, msg: String) -> CliCommandResult {
    CliCommandResult {
        command: cmd.to_owned(),
        exit_code: 1,
        output: vec![msg],
    }
}

fn json_lines(val: &Value) -> Vec<String> {
    serde_json::to_string_pretty(val)
        .unwrap_or_else(|_| "{}".to_owned())
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Strips `--format json` / `-f json` anywhere in `btp` arguments and returns `(want_json, cleaned_args)`.
fn strip_btp_format_flag(args: &[String]) -> (bool, Vec<String>) {
    let mut want_json = false;
    let mut cleaned = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--format" || a == "-f" {
            if let Some(val) = args.get(i + 1)
                && val.eq_ignore_ascii_case("json")
            {
                want_json = true;
            }
            i += 2;
            continue;
        }
        if let Some(val) = a
            .strip_prefix("--format=")
            .or_else(|| a.strip_prefix("-f="))
        {
            if val.eq_ignore_ascii_case("json") {
                want_json = true;
            }
            i += 1;
            continue;
        }
        cleaned.push(args[i].clone());
        i += 1;
    }
    (want_json, cleaned)
}

fn exec_btp(raw_args: &[String], topology: &mut PlatformTopology) -> (i32, Vec<String>, bool) {
    let (want_json, args) = strip_btp_format_flag(raw_args);

    if args.is_empty() || args[0] == "--help" || args[0] == "-h" || args[0] == "help" {
        return (
            0,
            vec![
                "SAP Business AI Platform CLI (`btp`) — Educational Sandbox".to_owned(),
                "Global flags: --format json | -f json".to_owned(),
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
            false,
        );
    }

    let actor = topology.target.user.clone();
    let ga_guid = topology.global_account.id.clone();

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
            if want_json {
                let doc = json!({
                    "loggedIn": true,
                    "user": topology.target.user,
                    "globalAccountGUID": topology.global_account.id,
                    "globalAccountDisplayName": topology.global_account.display_name,
                    "subaccountId": topology.target.subaccount_id
                });
                return (0, json_lines(&doc), true);
            }
            (
                0,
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
                false,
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
                    .find(|s| s.id == sa || s.name == sa || s.subdomain == sa || s.guid() == sa)
                {
                    topology.target.subaccount_id = found.id.clone();
                } else {
                    return (
                        1,
                        vec![format!(
                            "Subaccount '{sa}' not found in global account '{}' on SAP Business AI Platform.",
                            topology.global_account.id
                        )],
                        false,
                    );
                }
            }
            if want_json {
                let doc = json!({
                    "user": topology.target.user,
                    "globalAccountGUID": topology.global_account.id,
                    "globalAccountDisplayName": topology.global_account.display_name,
                    "subaccountId": topology.target.subaccount_id,
                    "subaccountGUID": topology.active_subaccount().map(Subaccount::guid),
                    "subaccountDisplayName": topology.active_subaccount().map(|s| s.display_name.as_str())
                });
                return (0, json_lines(&doc), true);
            }
            let sub_name = topology
                .active_subaccount()
                .map(|s| format!("{} ({})", s.display_name, s.id))
                .unwrap_or_else(|| "none".to_owned());
            (
                0,
                vec![
                    "Current SAP Business AI Platform CLI target:".to_owned(),
                    format!("  User:           {}", topology.target.user),
                    format!(
                        "  Global Account: {} ({})",
                        topology.global_account.display_name, topology.global_account.id
                    ),
                    format!("  Subaccount:     {sub_name}"),
                ],
                false,
            )
        }
        "get" => {
            let resource = args.get(1).map(String::as_str).unwrap_or("");
            match resource {
                "accounts/global-account" => {
                    let ga = &topology.global_account;
                    if want_json {
                        let doc = json!({
                            "guid": ga.id,
                            "globalAccountGUID": ga.id,
                            "displayName": ga.display_name,
                            "commercialModel": ga.commercial_model,
                            "regionHost": ga.region_host,
                            "subaccountsCount": topology.subaccounts.len(),
                            "entityState": "OK"
                        });
                        return (0, json_lines(&doc), true);
                    }
                    (
                        0,
                        vec![
                            format!("Global Account ID:   {}", ga.id),
                            format!("Display Name:        {}", ga.display_name),
                            format!("Commercial Model:    {}", ga.commercial_model),
                            format!("Region Host:         {}", ga.region_host),
                            format!("Subaccounts:         {}", topology.subaccounts.len()),
                        ],
                        false,
                    )
                }
                "accounts/subaccount" => {
                    let target = args
                        .get(2)
                        .map(String::as_str)
                        .unwrap_or(&topology.target.subaccount_id);
                    let Some(sub) = topology.subaccounts.iter().find(|s| {
                        s.id == target
                            || s.name == target
                            || s.subdomain == target
                            || s.guid() == target
                    }) else {
                        return (1, vec![format!("Subaccount '{target}' not found.")], false);
                    };
                    if want_json {
                        let doc = subaccount_to_cis_json(sub, &ga_guid, &actor);
                        return (0, json_lines(&doc), true);
                    }
                    (
                        0,
                        vec![
                            format!("Subaccount ID:   {}", sub.id),
                            format!("GUID:            {}", sub.guid()),
                            format!("Display Name:    {}", sub.display_name),
                            format!("Region:          {}", sub.region),
                            format!("Subdomain:       {}", sub.subdomain),
                        ],
                        false,
                    )
                }
                _ => (
                    1,
                    vec![format!(
                        "Unsupported 'btp get' resource '{resource}'. Try 'btp get accounts/global-account'."
                    )],
                    false,
                ),
            }
        }
        "list" => {
            let resource = args.get(1).map(String::as_str).unwrap_or("");
            match resource {
                "accounts/subaccount" | "accounts/subaccounts" => {
                    if want_json {
                        let items: Vec<Value> = topology
                            .subaccounts
                            .iter()
                            .map(|s| subaccount_to_cis_json(s, &ga_guid, &actor))
                            .collect();
                        let doc = json!({
                            "globalAccountGUID": ga_guid,
                            "subaccounts": items
                        });
                        return (0, json_lines(&doc), true);
                    }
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
                    (0, lines, false)
                }
                "accounts/entitlement" | "accounts/entitlements" => {
                    let target_sa = flag_value(&args[2..], &["--for-subaccount", "--subaccount"])
                        .unwrap_or(&topology.target.subaccount_id);
                    let Some(sub) = topology.subaccounts.iter().find(|s| {
                        s.id == target_sa || s.name == target_sa || s.guid() == target_sa
                    }) else {
                        return (
                            1,
                            vec![format!("Subaccount '{target_sa}' not found.")],
                            false,
                        );
                    };
                    if want_json {
                        let entitled_services: Vec<Value> = sub
                            .entitlements
                            .iter()
                            .map(|e| {
                                json!({
                                    "name": e.service_name,
                                    "displayName": e.service_display_name,
                                    "servicePlans": [{
                                        "name": e.plan,
                                        "quota": e.quota,
                                        "assigned": e.assigned,
                                        "used": e.used
                                    }]
                                })
                            })
                            .collect();
                        let doc = json!({
                            "globalAccountGUID": ga_guid,
                            "subaccountGUID": sub.guid(),
                            "subaccountId": sub.id,
                            "entitledServices": entitled_services
                        });
                        return (0, json_lines(&doc), true);
                    }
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
                    (0, lines, false)
                }
                "services/instance" | "services/instances" => {
                    if want_json {
                        let instances: Vec<Value> = topology
                            .active_space()
                            .map(|sp| {
                                sp.service_instances
                                    .iter()
                                    .map(|inst| {
                                        json!({
                                            "name": inst.name,
                                            "offering": inst.service,
                                            "displayName": inst.display_name,
                                            "plan": inst.plan,
                                            "status": inst.status,
                                            "boundApps": inst.bound_apps
                                        })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        let doc = json!({
                            "globalAccountGUID": ga_guid,
                            "instances": instances
                        });
                        return (0, json_lines(&doc), true);
                    }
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
                    (0, lines, false)
                }
                other => (
                    1,
                    vec![format!("Unsupported 'btp list' target '{other}'.")],
                    false,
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
                        return (1, vec![format!("Subaccount '{id}' already exists.")], false);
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

                    let created = Subaccount {
                        id: id.clone(),
                        name: id.clone(),
                        display_name: display_name.to_owned(),
                        region: region.to_owned(),
                        subdomain: subdomain.clone(),
                        directory_id: topology.directories.first().map(|d| d.id.clone()),
                        entitlements: Vec::new(),
                        cf_org: Some(cf_org),
                        kyma_namespaces: Vec::new(),
                    };
                    let cis_json = subaccount_to_cis_json(&created, &ga_guid, &actor);
                    topology.subaccounts.push(created);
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
                    if want_json {
                        return (0, json_lines(&cis_json), true);
                    }
                    (
                        0,
                        vec![format!(
                            "Created subaccount '{display_name}' (id: {id}, region: {region}, subdomain: {subdomain}) on SAP Business AI Platform."
                        )],
                        false,
                    )
                }
                "services/instance" => {
                    let name = flag_value(&args[2..], &["--name"]);
                    let offering = flag_value(&args[2..], &["--offering-name", "--service", "-s"]);
                    let plan =
                        flag_value(&args[2..], &["--plan-name", "--plan", "-p"]).unwrap_or("lite");
                    let (Some(name), Some(offering)) = (name, offering) else {
                        return (
                            1,
                            vec!["Usage: btp create services/instance --name <name> --offering-name <service> --plan-name <plan>".to_owned()],
                            false,
                        );
                    };
                    let display = service_display_name(offering);
                    if let Some(space) = topology.active_space_mut() {
                        if space.service_instances.iter().any(|s| s.name == name) {
                            return (
                                1,
                                vec![format!("Service instance '{name}' already exists.")],
                                false,
                            );
                        }
                        space.service_instances.push(CfServiceInstance {
                            name: name.to_owned(),
                            service: offering.to_owned(),
                            display_name: display.clone(),
                            plan: plan.to_owned(),
                            status: "create succeeded".to_owned(),
                            bound_apps: Vec::new(),
                            parameters: json!({}),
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
                    if want_json {
                        let doc = json!({
                            "name": name,
                            "offering": offering,
                            "displayName": display,
                            "plan": plan,
                            "status": "create succeeded"
                        });
                        return (0, json_lines(&doc), true);
                    }
                    (
                        0,
                        vec![format!(
                            "Created service instance '{name}' ({display}, plan: {plan})."
                        )],
                        false,
                    )
                }
                other => (
                    1,
                    vec![format!("Unsupported 'btp create' target '{other}'.")],
                    false,
                ),
            }
        }
        "assign" => {
            let resource = args.get(1).map(String::as_str).unwrap_or("");
            if resource != "accounts/entitlement" {
                return (
                    1,
                    vec![format!(
                        "Unsupported 'btp assign' target '{resource}'. Try 'btp assign accounts/entitlement'."
                    )],
                    false,
                );
            }
            let target_sa = flag_value(&args[2..], &["--to-subaccount", "--subaccount"])
                .unwrap_or(&topology.target.subaccount_id)
                .to_owned();
            let Some(service) = flag_value(&args[2..], &["--for-service", "--service"]) else {
                return (
                    1,
                    vec![
                        "Missing required flag '--for-service' for 'btp assign accounts/entitlement'."
                            .to_owned(),
                    ],
                    false,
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
                .find(|s| s.id == target_sa || s.name == target_sa || s.guid() == target_sa)
            else {
                return (
                    1,
                    vec![format!("Subaccount '{target_sa}' not found.")],
                    false,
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
            let sub_guid = sub.guid();

            topology.record_audit(
                actor,
                "btp.assign.entitlement",
                target_sa.clone(),
                "SUCCESS",
                format!("Assigned {amount} unit(s) of {display} ({plan}) to {target_sa}"),
            );
            if want_json {
                let doc = json!({
                    "globalAccountGUID": ga_guid,
                    "subaccountGUID": sub_guid,
                    "subaccountId": target_sa,
                    "service": service,
                    "displayName": display,
                    "plan": plan,
                    "assigned": amount
                });
                return (0, json_lines(&doc), true);
            }
            (
                0,
                vec![format!(
                    "Assigned {amount} unit(s) of {display} (offering: {service}, plan: {plan}) to subaccount '{target_sa}'."
                )],
                false,
            )
        }
        other => (
            1,
            vec![format!(
                "Unsupported 'btp' subcommand '{other}'. Run 'btp --help' to list supported commands."
            )],
            false,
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
            ok_res(full_cmd, lines)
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
            ok_res(full_cmd, lines)
        }
        "create-service" | "cs" => {
            let pos = positional_args(&args[1..], &["-c", "-t"]);
            if pos.len() < 3 {
                return err_res(
                    full_cmd,
                    "Usage: cf create-service <service> <plan> <instance> [-c <json>]".to_owned(),
                );
            }
            let (service, plan, instance) = (pos[0], pos[1], pos[2]);
            let params: Value = flag_value(&args[1..], &["-c"])
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_else(|| json!({}));
            let display = service_display_name(service);

            if let Some(space) = topology.active_space_mut() {
                if space.service_instances.iter().any(|s| s.name == instance) {
                    return err_res(
                        full_cmd,
                        format!(
                            "Service instance '{instance}' already exists in space '{}'.",
                            space.name
                        ),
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
            )
        }
        "delete-service" | "ds" => {
            let pos = positional_args(&args[1..], &[]);
            let Some(&instance) = pos.first() else {
                return err_res(full_cmd, "Usage: cf delete-service <instance>".to_owned());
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
            )
        }
        "bind-service" | "bs" => {
            let pos = positional_args(&args[1..], &["-c", "--binding-name"]);
            if pos.len() < 2 {
                return err_res(
                    full_cmd,
                    "Usage: cf bind-service <app> <service-instance>".to_owned(),
                );
            }
            let (app_name, svc_name) = (pos[0], pos[1]);
            let binding_name = flag_value(&args[1..], &["--binding-name"])
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{app_name}-{svc_name}"));

            let Some(space) = topology.active_space_mut() else {
                return err_res(full_cmd, "No active Cloud Foundry space.".to_owned());
            };
            if !space.apps.iter().any(|a| a.name == app_name) {
                return err_res(
                    full_cmd,
                    format!("App '{app_name}' not found in space '{}'.", space.name),
                );
            }
            if !space.service_instances.iter().any(|s| s.name == svc_name) {
                return err_res(
                    full_cmd,
                    format!(
                        "Service instance '{svc_name}' not found in space '{}'.",
                        space.name
                    ),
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
            )
        }
        "unbind-service" | "us" => {
            let pos = positional_args(&args[1..], &[]);
            if pos.len() < 2 {
                return err_res(
                    full_cmd,
                    "Usage: cf unbind-service <app> <service-instance>".to_owned(),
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
                )
            }
        }
        "env" => {
            let pos = positional_args(&args[1..], &[]);
            let Some(&app_name) = pos.first() else {
                return err_res(full_cmd, "Usage: cf env <app>".to_owned());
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
            ok_res(full_cmd, lines)
        }
        "logs" => {
            let pos = positional_args(&args[1..], &[]);
            let Some(&app_name) = pos.first() else {
                return err_res(full_cmd, "Usage: cf logs <app> --recent".to_owned());
            };
            let Some(app) = topology
                .active_space()
                .and_then(|sp| sp.apps.iter().find(|a| a.name == app_name))
            else {
                return err_res(full_cmd, format!("App '{app_name}' not found."));
            };
            let mut lines = vec![format!(
                "Retrieving logs for '{app_name}' (SAP Application Logging service on SAP platform)..."
            )];
            if app.logs.is_empty() {
                lines.push("  (no recent log entries)".to_owned());
            } else {
                lines.extend(app.logs.clone());
            }
            ok_res(full_cmd, lines)
        }
        "restart" => {
            let pos = positional_args(&args[1..], &[]);
            let Some(&app_name) = pos.first() else {
                return err_res(full_cmd, "Usage: cf restart <app>".to_owned());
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
                return err_res(full_cmd, format!("App '{app_name}' not found."));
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
            )
        }
        other => err_res(
            full_cmd,
            format!(
                "Unsupported 'cf' subcommand '{other}'. Run 'cf --help' to list supported commands."
            ),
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
    _console: &mut ConsoleBuffer,
) -> CliCommandResult {
    if args.first().map(String::as_str) != Some("build") {
        return err_res(full_cmd, "Supported mbt command: 'mbt build'".to_owned());
    }
    let Some(doc) = mta_doc else {
        return err_res(
            full_cmd,
            "Cannot run 'mbt build': no valid mta.yaml found in workspace.".to_owned(),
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
    ok_res(full_cmd, lines)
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
