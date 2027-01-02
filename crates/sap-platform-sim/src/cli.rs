//! Interactive `btp`, `cf`, `mbt`, `curl`, `jq`, `kubectl`, `hana-cli`, `aem`, and shell
//! builtin CLI parser & stateful session executor mutating the live in-memory
//! **SAP Business AI Platform** topology and Advanced Event Mesh broker.

use crate::cis_api::{directory_to_cis_json, exec_curl_cli, subaccount_to_cis_json};
use crate::destinations::merge_workspace_destinations;
use crate::event_broker::{EventBroker, exec_aem_cli};
use crate::hana_cli::exec_hana_cli_with_files;
use crate::jq::run_jq_cli_with_files;
use crate::kyma::exec_kubectl_cli;
use crate::mta::{MtaDocument, MtaGraph, parse_and_analyze_mta, simulate_mta_deploy};
use crate::topology::{
    AuditLogEntry, CfApp, CfOrg, CfRoute, CfServiceBinding, CfServiceInstance, CfServiceKey,
    CfSpace, Directory, Entitlement, PlatformTopology, RoleCollectionRecord, Subaccount,
    default_topology, deterministic_uuid, service_display_name,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use regex::RegexBuilder;
use sap_playground_core::diagnostics::ConsoleBuffer;
use sap_playground_core::{
    CloudEvent, ConsoleLevel, DiagnosticSeverity, MAX_WORKSPACE_FILES, MAX_WORKSPACE_SOURCE_BYTES,
    PlaygroundDiagnostic, QuickFix, RuntimeContext, TextEdit, WorkspaceFile, validate_workspace,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Maximum number of past commands replayed from `history` in [`run_cli_session`].
pub const MAX_CLI_HISTORY_REPLAY: usize = 250;

/// Maximum total command executions (including chains, pipelines, and `$(...)`) per CLI session.
pub const MAX_CLI_STEPS: usize = 500;

/// Maximum nesting depth for `$(...)` command substitutions.
const MAX_CMD_SUBST_DEPTH: usize = 8;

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

/// One simulated Git commit recorded during an interactive CLI session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulatedGitCommit {
    pub sha: String,
    pub message: String,
    pub author: String,
    pub files: Vec<String>,
}

/// Lightweight in-memory Git repository state for simulated `git` CLI commands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulatedGitState {
    pub initialized: bool,
    pub branch: String,
    #[serde(default)]
    pub staged: Vec<String>,
    #[serde(default)]
    pub commits: Vec<SimulatedGitCommit>,
}

/// Stateful interactive terminal session holding one live [`PlatformTopology`],
/// [`EventBroker`], virtual workspace files, and persisted shell variables.
#[derive(Debug, Clone)]
pub struct PlatformCliSession {
    pub cwd: String,
    pub topology: PlatformTopology,
    pub broker: EventBroker,
    pub files: Vec<WorkspaceFile>,
    pub vars: BTreeMap<String, String>,
    pub git: SimulatedGitState,
    pub steps_executed: usize,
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
            vars: BTreeMap::new(),
            git: SimulatedGitState::default(),
            steps_executed: 0,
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

    /// Executes a single command line (supporting `&&` chaining, `|` pipelines, redirection,
    /// shell variables, and `$(...)` command substitution) against this session.
    pub fn exec(&mut self, command: &str) -> (bool, Vec<CliOutputLine>) {
        let trimmed = command.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return (true, Vec::new());
        }
        if trimmed == "clear" {
            return (true, Vec::new());
        }

        let mut console = ConsoleBuffer::default();
        let mut out_lines = Vec::new();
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
            let outcome = {
                let mut shell_ctx = ShellCtx {
                    files: &mut self.files,
                    vars: &mut self.vars,
                    git: &mut self.git,
                    steps_executed: &mut self.steps_executed,
                    topology: &mut self.topology,
                    broker: &mut self.broker,
                    mta_doc: self.mta_doc.as_ref(),
                    cwd: &self.cwd,
                    console: &mut console,
                    diagnostics: &mut self.diagnostics,
                };
                execute_line_with_chains(line, 1, &mut shell_ctx, 0)
            };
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

/// Stateless replay wrapper: validates `files`, replays up to [`MAX_CLI_HISTORY_REPLAY`]
/// commands from `history`, executes optional `command`, and computes optional Tab
/// `complete_prefix` completions against one live [`PlatformCliSession`].
pub fn run_cli_session(
    files: &[WorkspaceFile],
    history: &[String],
    command: Option<&str>,
    complete_prefix: Option<&str>,
    ctx: &RuntimeContext,
) -> CliSessionResult {
    if let Err(err) = validate_workspace(files) {
        let session = PlatformCliSession::new(&[], ctx);
        return session.snapshot(
            false,
            vec![CliOutputLine::new("error", err.to_string())],
            Vec::new(),
        );
    }

    let mut session = PlatformCliSession::new(files, ctx);
    let replay_start = history.len().saturating_sub(MAX_CLI_HISTORY_REPLAY);
    for past_cmd in &history[replay_start..] {
        let _ = session.exec(past_cmd);
        if session.steps_executed >= MAX_CLI_STEPS {
            break;
        }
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
        "aem", "btp", "cat", "cds", "cf", "clear", "curl", "cut", "echo", "env", "export", "git",
        "grep", "hana-cli", "head", "help", "jq", "jwt", "kubectl", "ls", "mbt", "npm", "pwd",
        "sed", "tail", "tr", "wc",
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
            "cds" => vec![
                "add".to_owned(),
                "bind".to_owned(),
                "build".to_owned(),
                "compile".to_owned(),
                "init".to_owned(),
                "version".to_owned(),
                "watch".to_owned(),
            ],
            "npm" => vec![
                "add".to_owned(),
                "ci".to_owned(),
                "install".to_owned(),
                "run".to_owned(),
                "start".to_owned(),
            ],
            "git" => vec![
                "add".to_owned(),
                "branch".to_owned(),
                "commit".to_owned(),
                "init".to_owned(),
                "log".to_owned(),
                "status".to_owned(),
            ],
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
            "add".to_owned(),
            "assign".to_owned(),
            "create".to_owned(),
            "delete".to_owned(),
            "enable".to_owned(),
            "get".to_owned(),
            "list".to_owned(),
            "login".to_owned(),
            "target".to_owned(),
        ],
        ["get"] => vec![
            "accounts/directory".to_owned(),
            "accounts/global-account".to_owned(),
            "accounts/subaccount".to_owned(),
        ],
        ["list"] => vec![
            "accounts/available-region".to_owned(),
            "accounts/directory".to_owned(),
            "accounts/entitlement".to_owned(),
            "accounts/environment-instance".to_owned(),
            "accounts/subaccount".to_owned(),
            "accounts/subscription".to_owned(),
            "security/role".to_owned(),
            "security/role-collection".to_owned(),
            "security/trust".to_owned(),
            "security/user".to_owned(),
            "services/binding".to_owned(),
            "services/instance".to_owned(),
            "services/offering".to_owned(),
            "services/plan".to_owned(),
        ],
        ["create"] => vec![
            "accounts/directory".to_owned(),
            "accounts/subaccount".to_owned(),
            "security/role-collection".to_owned(),
            "services/instance".to_owned(),
        ],
        ["delete"] => vec![
            "accounts/directory".to_owned(),
            "accounts/subaccount".to_owned(),
        ],
        ["enable"] => vec!["autocomplete".to_owned()],
        ["assign"] => vec![
            "accounts/entitlement".to_owned(),
            "security/role".to_owned(),
            "security/role-collection".to_owned(),
        ],
        ["add"] => vec!["security/role".to_owned()],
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
            "create-service-key".to_owned(),
            "delete-service".to_owned(),
            "delete-service-key".to_owned(),
            "deploy".to_owned(),
            "env".to_owned(),
            "login".to_owned(),
            "logs".to_owned(),
            "push".to_owned(),
            "restart".to_owned(),
            "routes".to_owned(),
            "service".to_owned(),
            "service-key".to_owned(),
            "service-keys".to_owned(),
            "services".to_owned(),
            "target".to_owned(),
            "unbind-service".to_owned(),
            "update-service".to_owned(),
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
        "service" | "update-service" | "delete-service" | "ds" | "create-service-key" | "csk"
        | "service-key" | "sk" | "service-keys" | "sks" | "delete-service-key" | "dsk" => {
            svc_names()
        }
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
            "hana-cloud".to_owned(),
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
            "connect".to_owned(),
            "connectViaServiceKey".to_owned(),
            "export".to_owned(),
            "healthCheck".to_owned(),
            "import".to_owned(),
            "inspectTable".to_owned(),
            "inspectView".to_owned(),
            "procedures".to_owned(),
            "querySimple".to_owned(),
            "schemas".to_owned(),
            "status".to_owned(),
            "tables".to_owned(),
            "version".to_owned(),
            "views".to_owned(),
        ];
    }
    if prev_tokens[1].eq_ignore_ascii_case("inspectTable")
        || prev_tokens[1].eq_ignore_ascii_case("export")
    {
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
    if prev_tokens[1].eq_ignore_ascii_case("inspectView") {
        return vec![
            "V_INTERACTION".to_owned(),
            "ZI_FLIGHT_ANALYTICS".to_owned(),
            "ZI_TRAVEL_SUMMARY".to_owned(),
            "V_SEMANTIC_DOCS".to_owned(),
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

/// Given `chars[open_paren_idx] == '('` (from a `$(` command substitution), returns the
/// index of the matching closing `')'`, respecting nested `$(...)`, quotes, and escapes.
fn find_matching_cmd_subst_end(chars: &[char], open_paren_idx: usize) -> Option<usize> {
    let mut i = open_paren_idx + 1;
    let mut depth = 1usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if ch == '\\' && !in_single {
            escaped = true;
            i += 1;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            if ch == '(' {
                depth += 1;
            } else if ch == ')' {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
        } else if in_double
            && ch == '$'
            && chars.get(i + 1) == Some(&'(')
            && let Some(nested_end) = find_matching_cmd_subst_end(chars, i + 1)
        {
            i = nested_end + 1;
            continue;
        }
        i += 1;
    }
    None
}

/// Splits a command line on unquoted `&&` operators (ignoring trailing `#` comments and `$(...)`).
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
        if !in_single
            && ch == '$'
            && chars.get(i + 1) == Some(&'(')
            && let Some(end_idx) = find_matching_cmd_subst_end(&chars, i + 1)
        {
            for c in &chars[i..=end_idx] {
                current.push(*c);
            }
            i = end_idx + 1;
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

/// Splits a single chain segment on unquoted `|` pipeline operators (respecting `$(...)`).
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
        if !in_single
            && ch == '$'
            && chars.get(i + 1) == Some(&'(')
            && let Some(end_idx) = find_matching_cmd_subst_end(&chars, i + 1)
        {
            for c in &chars[i..=end_idx] {
                current.push(*c);
            }
            i = end_idx + 1;
            continue;
        }
        if ch == '#' && !in_single && !in_double && (i == 0 || chars[i - 1].is_whitespace()) {
            break;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RedirectMode {
    Truncate,
    Append,
}

#[derive(Debug, Clone)]
struct Redirection {
    raw_path: String,
    mode: RedirectMode,
}

/// Strips `2>/dev/null`, `2> /dev/null`, `2>&1` and extracts optional stdout redirection
/// (`> file` / `>> file`), respecting quotes and `$(...)`.
fn extract_stage_redirection(stage: &str) -> Result<(String, Option<Redirection>), String> {
    let chars: Vec<char> = stage.chars().collect();
    let mut cleaned = String::with_capacity(stage.len());
    let mut redir: Option<Redirection> = None;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            cleaned.push(ch);
            escaped = false;
            i += 1;
            continue;
        }
        if ch == '\\' && !in_single {
            cleaned.push(ch);
            escaped = true;
            i += 1;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            cleaned.push(ch);
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            cleaned.push(ch);
            i += 1;
            continue;
        }
        if !in_single
            && ch == '$'
            && chars.get(i + 1) == Some(&'(')
            && let Some(end_idx) = find_matching_cmd_subst_end(&chars, i + 1)
        {
            for c in &chars[i..=end_idx] {
                cleaned.push(*c);
            }
            i = end_idx + 1;
            continue;
        }
        if !in_single && !in_double {
            if ch == '#' && (i == 0 || chars[i - 1].is_whitespace()) {
                break;
            }
            // Strip stderr redirections: `2>/dev/null`, `2> /dev/null`, `2>&1`
            let at_boundary = i == 0 || chars[i - 1].is_whitespace();
            if at_boundary && ch == '2' && chars.get(i + 1) == Some(&'>') {
                let mut j = i + 2;
                if chars.get(j) == Some(&'>') {
                    j += 1;
                }
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                let (_, next_idx) = read_raw_word(&chars, j);
                i = next_idx;
                continue;
            }
            // Stdout redirection: `1>>`, `1>`, `>>`, `>` (only at token boundary so AEM
            // wildcard topics like `sap/s4/>` are preserved verbatim!)
            let is_fd1 = at_boundary && ch == '1' && chars.get(i + 1) == Some(&'>');
            if is_fd1 || (at_boundary && ch == '>') {
                let mut j = if is_fd1 { i + 2 } else { i + 1 };
                let mode = if chars.get(j) == Some(&'>') {
                    j += 1;
                    RedirectMode::Append
                } else {
                    RedirectMode::Truncate
                };
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                let (target, next_idx) = read_raw_word(&chars, j);
                if target.is_empty() {
                    return Err("Syntax error: missing filename after '>' redirection.".to_owned());
                }
                redir = Some(Redirection {
                    raw_path: target,
                    mode,
                });
                i = next_idx;
                continue;
            }
        }
        cleaned.push(ch);
        i += 1;
    }

    Ok((cleaned.trim().to_owned(), redir))
}

fn read_raw_word(chars: &[char], start: usize) -> (String, usize) {
    let mut i = start;
    let mut word = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            word.push(ch);
            escaped = false;
            i += 1;
            continue;
        }
        if ch == '\\' && !in_single {
            word.push(ch);
            escaped = true;
            i += 1;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            word.push(ch);
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            word.push(ch);
            i += 1;
            continue;
        }
        if !in_single && !in_double && (ch.is_whitespace() || ch == '>' || ch == '|' || ch == '#') {
            break;
        }
        word.push(ch);
        i += 1;
    }
    (word, i)
}

/// Splits a stage into raw shell tokens while preserving quotes and `$(...)` intact so
/// variable expansion & command substitution can be performed quote-aware per token.
fn split_raw_shell_tokens(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_token = false;
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if escaped {
            current.push(ch);
            escaped = false;
            has_token = true;
            i += 1;
            continue;
        }
        if ch == '\\' && !in_single {
            current.push(ch);
            escaped = true;
            has_token = true;
            i += 1;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            current.push(ch);
            has_token = true;
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            current.push(ch);
            has_token = true;
            i += 1;
            continue;
        }
        if !in_single
            && ch == '$'
            && chars.get(i + 1) == Some(&'(')
            && let Some(end_idx) = find_matching_cmd_subst_end(&chars, i + 1)
        {
            for c in &chars[i..=end_idx] {
                current.push(*c);
            }
            has_token = true;
            i = end_idx + 1;
            continue;
        }
        if ch == '#' && !in_single && !in_double && !has_token {
            break;
        }
        if ch.is_whitespace() && !in_single && !in_double {
            if has_token {
                tokens.push(std::mem::take(&mut current));
                has_token = false;
            }
            i += 1;
            continue;
        }
        current.push(ch);
        has_token = true;
        i += 1;
    }

    if has_token {
        tokens.push(current);
    }
    tokens
}

fn is_valid_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn lookup_shell_var(name: &str, ctx: &ShellCtx<'_>) -> String {
    if let Some(val) = ctx.vars.get(name) {
        return val.clone();
    }
    match name {
        "USER" => ctx.topology.target.user.clone(),
        "PWD" => ctx.cwd.to_owned(),
        "PLATFORM" => "SAP Business AI Platform".to_owned(),
        "GLOBAL_ACCOUNT" => ctx.topology.global_account.id.clone(),
        "SUBACCOUNT" => ctx.topology.target.subaccount_id.clone(),
        "CF_ORG" => ctx.topology.target.cf_org.clone(),
        "CF_SPACE" => ctx.topology.target.cf_space.clone(),
        "VCAP_SERVICES" => serde_json::to_string(&ctx.topology.generate_vcap_services(None))
            .unwrap_or_else(|_| "{}".to_owned()),
        "VCAP_APPLICATION" => serde_json::to_string(&ctx.topology.generate_vcap_application(None))
            .unwrap_or_else(|_| "{}".to_owned()),
        _ => String::new(),
    }
}

/// Expands quotes, backslash escapes, `$VAR`, `${VAR}`, and `$(...)` in one raw shell token.
fn expand_raw_token(
    raw: &str,
    line_no: usize,
    ctx: &mut ShellCtx<'_>,
    subst_depth: usize,
) -> Result<String, String> {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(raw.len());
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch == '\\' && !in_single {
            if let Some(&next_ch) = chars.get(i + 1)
                && (!in_double || matches!(next_ch, '"' | '$' | '\\' | '`'))
            {
                out.push(next_ch);
                i += 2;
                continue;
            }
            out.push('\\');
            i += 1;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && ch == '$' {
            if chars.get(i + 1) == Some(&'(') {
                let Some(end_idx) = find_matching_cmd_subst_end(&chars, i + 1) else {
                    return Err("Unterminated command substitution '$('".to_owned());
                };
                if subst_depth >= MAX_CMD_SUBST_DEPTH {
                    return Err(format!(
                        "Command substitution nesting depth exceeded (max {MAX_CMD_SUBST_DEPTH})"
                    ));
                }
                if *ctx.steps_executed >= MAX_CLI_STEPS {
                    return Err(format!(
                        "CLI step limit exceeded (max {MAX_CLI_STEPS} command executions per session)."
                    ));
                }
                let inner: String = chars[i + 2..end_idx].iter().collect();
                let inner_outcome = execute_line_with_chains(&inner, line_no, ctx, subst_depth + 1);
                if inner_outcome.exit_code != 0 && *ctx.steps_executed >= MAX_CLI_STEPS {
                    return Err(inner_outcome
                        .output
                        .into_iter()
                        .next()
                        .unwrap_or_else(|| "CLI step limit exceeded".to_owned()));
                }
                let captured = inner_outcome.output.join("\n");
                out.push_str(captured.trim_end_matches(['\n', '\r']));
                i = end_idx + 1;
                continue;
            }
            if chars.get(i + 1) == Some(&'{') {
                let mut j = i + 2;
                let mut var_name = String::new();
                while j < chars.len() && chars[j] != '}' {
                    var_name.push(chars[j]);
                    j += 1;
                }
                if j < chars.len() && chars[j] == '}' {
                    out.push_str(&lookup_shell_var(&var_name, ctx));
                    i = j + 1;
                    continue;
                }
            }
            if let Some(&next_ch) = chars.get(i + 1)
                && (next_ch.is_ascii_alphabetic() || next_ch == '_')
            {
                let mut j = i + 1;
                let mut var_name = String::new();
                while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                    var_name.push(chars[j]);
                    j += 1;
                }
                out.push_str(&lookup_shell_var(&var_name, ctx));
                i = j;
                continue;
            }
        }
        out.push(ch);
        i += 1;
    }

    Ok(out)
}

fn infer_workspace_lang(name: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".json") {
        Some("json".to_owned())
    } else if lower.ends_with(".yaml") || lower.ends_with(".yml") {
        Some("yaml".to_owned())
    } else if lower.ends_with(".csv") {
        Some("csv".to_owned())
    } else {
        Some("text".to_owned())
    }
}

fn write_vfs_file(
    files: &mut Vec<WorkspaceFile>,
    raw_path: &str,
    lines: &[String],
    mode: RedirectMode,
) -> Result<(), String> {
    let clean_name = raw_path
        .trim()
        .trim_start_matches("/workspace/")
        .trim_start_matches("./");
    if clean_name.is_empty() {
        return Err("Invalid redirection filename.".to_owned());
    }
    if clean_name == "/dev/null" {
        return Ok(());
    }

    let addition = if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    };

    let norm = clean_name.to_ascii_lowercase();
    let slash_target = format!("/{norm}");
    let existing_idx = files.iter().position(|f| {
        let lower = f.name.to_ascii_lowercase();
        lower == norm || lower.ends_with(&slash_target)
    });

    let new_content = match (existing_idx, mode) {
        (Some(idx), RedirectMode::Append) => {
            let mut combined = files[idx].content.clone();
            if !combined.is_empty() && !combined.ends_with('\n') && !addition.is_empty() {
                combined.push('\n');
            }
            combined.push_str(&addition);
            combined
        }
        _ => addition,
    };

    if existing_idx.is_none() && files.len() >= MAX_WORKSPACE_FILES {
        return Err(format!(
            "SANDBOX_LIMIT_FILES: cannot create '{clean_name}' (max {MAX_WORKSPACE_FILES} workspace files)"
        ));
    }

    let current_total: usize = files.iter().map(|f| f.content.len()).sum();
    let prev_len = existing_idx
        .map(|idx| files[idx].content.len())
        .unwrap_or(0);
    let projected_total = current_total
        .saturating_sub(prev_len)
        .saturating_add(new_content.len());
    if projected_total > MAX_WORKSPACE_SOURCE_BYTES {
        return Err(format!(
            "SANDBOX_LIMIT_SIZE: redirected output to '{clean_name}' exceeds workspace limit ({MAX_WORKSPACE_SOURCE_BYTES} bytes)"
        ));
    }

    if let Some(idx) = existing_idx {
        files[idx].content = new_content;
    } else {
        files.push(WorkspaceFile {
            name: clean_name.to_owned(),
            lang: infer_workspace_lang(clean_name),
            content: new_content,
        });
    }
    Ok(())
}

struct ShellCtx<'a> {
    files: &'a mut Vec<WorkspaceFile>,
    vars: &'a mut BTreeMap<String, String>,
    git: &'a mut SimulatedGitState,
    steps_executed: &'a mut usize,
    topology: &'a mut PlatformTopology,
    broker: &'a mut EventBroker,
    mta_doc: Option<&'a MtaDocument>,
    cwd: &'a str,
    console: &'a mut ConsoleBuffer,
    diagnostics: &'a mut Vec<PlaygroundDiagnostic>,
}

struct LineExecOutcome {
    exit_code: i32,
    output: Vec<String>,
    is_json: bool,
    is_success: bool,
    cleared: bool,
}

/// Executes a sequence of CLI command lines (`btp`, `cf`, `mbt`, `curl`, `jq`, `kubectl`,
/// `hana-cli`, `aem`, plus shell pipelines/chaining, variables, redirection, and builtins)
/// against `topology`.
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
    let mut vfs_files = files.to_vec();
    let mut vars = BTreeMap::new();
    let mut git = SimulatedGitState::default();
    let mut steps_executed = 0usize;

    for raw_block in commands {
        for raw_line in raw_block.lines() {
            line_no += 1;
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if split_raw_shell_tokens(trimmed).is_empty() {
                continue;
            }

            console.push(ConsoleLevel::Info, format!("$ {trimmed}"));

            let outcome = {
                let mut shell_ctx = ShellCtx {
                    files: &mut vfs_files,
                    vars: &mut vars,
                    git: &mut git,
                    steps_executed: &mut steps_executed,
                    topology,
                    broker: &mut broker,
                    mta_doc,
                    cwd: "/workspace",
                    console,
                    diagnostics,
                };
                execute_line_with_chains(trimmed, line_no, &mut shell_ctx, 0)
            };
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

fn execute_line_with_chains(
    full_line: &str,
    line_no: usize,
    ctx: &mut ShellCtx<'_>,
    subst_depth: usize,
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
        let seg_outcome = execute_pipeline(segment, line_no, ctx, subst_depth);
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

fn execute_pipeline(
    segment: &str,
    line_no: usize,
    ctx: &mut ShellCtx<'_>,
    subst_depth: usize,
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
        let (clean_stage, redirection) = match extract_stage_redirection(&stage) {
            Ok(parsed) => parsed,
            Err(err) => {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec![err],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
        };

        let raw_tokens = split_raw_shell_tokens(&clean_stage);
        if raw_tokens.is_empty() {
            continue;
        }

        let mut args = Vec::with_capacity(raw_tokens.len());
        for raw_tok in &raw_tokens {
            match expand_raw_token(raw_tok, line_no, ctx, subst_depth) {
                Ok(expanded) => args.push(expanded),
                Err(err) => {
                    return LineExecOutcome {
                        exit_code: 1,
                        output: vec![err],
                        is_json: false,
                        is_success: false,
                        cleared: false,
                    };
                }
            }
        }

        let mut outcome =
            execute_single_command(&clean_stage, line_no, &args, stdin_buf.as_deref(), ctx);
        if outcome.exit_code != 0 {
            return outcome;
        }

        if let Some(redir) = redirection {
            let expanded_path = match expand_raw_token(&redir.raw_path, line_no, ctx, subst_depth) {
                Ok(p) => p,
                Err(err) => {
                    return LineExecOutcome {
                        exit_code: 1,
                        output: vec![err],
                        is_json: false,
                        is_success: false,
                        cleared: false,
                    };
                }
            };
            if let Err(err) = write_vfs_file(ctx.files, &expanded_path, &outcome.output, redir.mode)
            {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec![err],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
            outcome.output.clear();
            outcome.is_json = false;
        }

        stdin_buf = Some(outcome.output.join("\n"));
        last = outcome;
    }

    last
}

fn execute_single_command(
    full_cmd: &str,
    line_no: usize,
    args: &[String],
    stdin: Option<&str>,
    ctx: &mut ShellCtx<'_>,
) -> LineExecOutcome {
    if *ctx.steps_executed >= MAX_CLI_STEPS {
        return LineExecOutcome {
            exit_code: 1,
            output: vec![format!(
                "CLI step limit exceeded (max {MAX_CLI_STEPS} command executions per session)."
            )],
            is_json: false,
            is_success: false,
            cleared: false,
        };
    }
    *ctx.steps_executed += 1;

    // Standalone shell variable assignment: `VAR=val`
    if args.len() == 1
        && let Some((name, val)) = args[0].split_once('=')
        && is_valid_var_name(name)
    {
        ctx.vars.insert(name.to_owned(), val.to_owned());
        return LineExecOutcome {
            exit_code: 0,
            output: Vec::new(),
            is_json: false,
            is_success: false,
            cleared: false,
        };
    }

    let mut sink = ConsoleBuffer::default();
    match args[0].as_str() {
        "export" => {
            if args.len() == 1 {
                let mut lines: Vec<String> = ctx
                    .vars
                    .iter()
                    .map(|(k, v)| format!("export {k}={v}"))
                    .collect();
                lines.sort();
                return LineExecOutcome {
                    exit_code: 0,
                    output: lines,
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
            for item in &args[1..] {
                if let Some((name, val)) = item.split_once('=') {
                    if !is_valid_var_name(name) {
                        return LineExecOutcome {
                            exit_code: 1,
                            output: vec![format!("export: '{name}': not a valid identifier")],
                            is_json: false,
                            is_success: false,
                            cleared: false,
                        };
                    }
                    ctx.vars.insert(name.to_owned(), val.to_owned());
                } else if !is_valid_var_name(item) {
                    return LineExecOutcome {
                        exit_code: 1,
                        output: vec![format!("export: '{item}': not a valid identifier")],
                        is_json: false,
                        is_success: false,
                        cleared: false,
                    };
                }
            }
            LineExecOutcome {
                exit_code: 0,
                output: Vec::new(),
                is_json: false,
                is_success: false,
                cleared: false,
            }
        }
        "btp" => {
            let (exit_code, output, is_json) = exec_btp(&args[1..], ctx.topology);
            LineExecOutcome {
                exit_code,
                output,
                is_json,
                is_success: exit_code == 0 && !is_json,
                cleared: false,
            }
        }
        "cf" => {
            let (res, is_json) = exec_cf(
                full_cmd,
                line_no,
                &args[1..],
                ctx.files,
                ctx.topology,
                ctx.mta_doc,
                ctx.console,
                ctx.diagnostics,
            );
            LineExecOutcome {
                exit_code: res.exit_code,
                output: res.output,
                is_json,
                is_success: res.exit_code == 0 && !is_json,
                cleared: false,
            }
        }
        "cds" => exec_cds(full_cmd, &args[1..], ctx),
        "npm" => exec_npm(full_cmd, line_no, &args[1..], ctx),
        "git" => exec_git(&args[1..], ctx),
        "mbt" => {
            let res = exec_mbt(full_cmd, &args[1..], ctx.mta_doc, &mut sink);
            LineExecOutcome {
                exit_code: res.exit_code,
                output: res.output,
                is_json: false,
                is_success: res.exit_code == 0,
                cleared: false,
            }
        }
        "curl" => {
            let (exit_code, output, is_json) = exec_curl_cli(&args[1..], ctx.files, ctx.topology);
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
            match run_jq_cli_with_files(&args[1..], input_str, ctx.files) {
                Ok(lines) => {
                    let is_raw = args[1..]
                        .iter()
                        .any(|a| a == "-r" || a == "--raw-output" || a == "-rc" || a == "-cr");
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
            let (exit_code, output, is_json) =
                exec_kubectl_cli(&args[1..], ctx.files, ctx.topology);
            LineExecOutcome {
                exit_code,
                output,
                is_json,
                is_success: exit_code == 0 && !is_json,
                cleared: false,
            }
        }
        "hana-cli" => {
            let (exit_code, output, is_json) =
                exec_hana_cli_with_files(&args[1..], ctx.files, ctx.topology);
            LineExecOutcome {
                exit_code,
                output,
                is_json,
                is_success: false,
                cleared: false,
            }
        }
        "aem" => {
            let (exit_code, output, is_json) = exec_aem_cli(&args[1..], ctx.broker, ctx.topology);
            LineExecOutcome {
                exit_code,
                output,
                is_json,
                is_success: exit_code == 0 && !is_json,
                cleared: false,
            }
        }
        "ls" => {
            let mut names: Vec<String> = ctx.files.iter().map(|f| f.name.clone()).collect();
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
                if let Some(ws) = find_ws_file(ctx.files, file_arg) {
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
            let vcap_svc = serde_json::to_string(&ctx.topology.generate_vcap_services(None))
                .unwrap_or_else(|_| "{}".to_owned());
            let vcap_app = serde_json::to_string(&ctx.topology.generate_vcap_application(None))
                .unwrap_or_else(|_| "{}".to_owned());
            let mut lines = vec![
                format!("USER={}", ctx.topology.target.user),
                format!("PWD={}", ctx.cwd),
                "PLATFORM=SAP Business AI Platform".to_owned(),
                format!("GLOBAL_ACCOUNT={}", ctx.topology.global_account.id),
                format!("SUBACCOUNT={}", ctx.topology.target.subaccount_id),
                format!("CF_ORG={}", ctx.topology.target.cf_org),
                format!("CF_SPACE={}", ctx.topology.target.cf_space),
                format!("VCAP_SERVICES={vcap_svc}"),
                format!("VCAP_APPLICATION={vcap_app}"),
            ];
            for (k, v) in ctx.vars.iter() {
                lines.push(format!("{k}={v}"));
            }
            LineExecOutcome {
                exit_code: 0,
                output: lines,
                is_json: false,
                is_success: false,
                cleared: false,
            }
        }
        "echo" => {
            let text = args[1..].join(" ");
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
            output: vec![ctx.cwd.to_owned()],
            is_json: false,
            is_success: false,
            cleared: false,
        },
        "grep" => exec_grep(&args[1..], stdin, ctx.files),
        "sed" => exec_sed(&args[1..], stdin, ctx.files),
        "cut" => exec_cut(&args[1..], stdin, ctx.files),
        "head" => exec_head(&args[1..], stdin, ctx.files),
        "tail" => exec_tail(&args[1..], stdin, ctx.files),
        "wc" => exec_wc(&args[1..], stdin, ctx.files),
        "jwt" => exec_jwt(&args[1..], stdin),
        "tr" => exec_tr(&args[1..], stdin),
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
                "  btp       SAP Business AI Platform account, security & entitlement CLI (supports --format json)".to_owned(),
                "  cf        Cloud Foundry runtime on SAP platform CLI (apps, services, service, update-service, service-key, push, deploy, env)".to_owned(),
                "  cds       SAP Cloud Application Programming Model CLI (init, build, compile --to xsuaa, bind, watch, version)".to_owned(),
                "  npm       Node.js package manager simulator (install, start, run)".to_owned(),
                "  git       Git workflow simulator (init, status, add, commit, log)".to_owned(),
                "  mbt       Multi-Target Application Build Tool (mbt build)".to_owned(),
                "  curl      SAP Cloud Management service on SAP platform REST API emulator".to_owned(),
                "  jq        Pure-Rust JSON filter evaluator (pipeable or file input: jq -r '...' file.json)".to_owned(),
                "  kubectl   Kyma runtime on SAP platform CLI (get, apply -f, describe, logs, delete)".to_owned(),
                "  hana-cli  SAP HANA Cloud CLI (connect, schemas, tables, views, procedures, inspectTable, inspectView, querySimple, healthCheck)".to_owned(),
                "  aem       SAP Integration Suite, advanced event mesh CLI (queues, subscribe, publish)".to_owned(),
                "Shell builtins: ls, cat, env, export, echo, pwd, grep, sed, cut, head, tail, wc, jwt, tr, clear, help".to_owned(),
                "Supports: | pipelines, && chaining, > / >> virtual file redirection, $VAR / ${VAR}, $(...) substitution".to_owned(),
            ],
            is_json: false,
            is_success: false,
            cleared: false,
        },
        other => LineExecOutcome {
            exit_code: 1,
            output: vec![format!(
                "Unknown command '{other}'. Supported CLIs in SAP Business AI Platform sandbox: btp, cf, cds, npm, git, mbt, curl, jq, kubectl, hana-cli, aem (run 'help' for details)."
            )],
            is_json: false,
            is_success: false,
            cleared: false,
        },
    }
}

fn read_text_input(
    file_arg: Option<&str>,
    stdin: Option<&str>,
    files: &[WorkspaceFile],
    tool_name: &str,
) -> Result<String, String> {
    if let Some(path) = file_arg {
        let Some(ws) = find_ws_file(files, path) else {
            return Err(format!("{tool_name}: {path}: No such workspace file"));
        };
        Ok(ws.content.clone())
    } else {
        Ok(stdin.unwrap_or("").to_owned())
    }
}

fn exec_grep(args: &[String], stdin: Option<&str>, files: &[WorkspaceFile]) -> LineExecOutcome {
    let mut ignore_case = false;
    let mut invert = false;
    let mut extended = false;
    let mut fixed = false;
    let mut line_numbers = false;
    let mut count_only = false;
    let mut pattern: Option<String> = None;
    let mut file_arg: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "-e" {
            if let Some(p) = args.get(i + 1) {
                pattern = Some(p.clone());
                i += 2;
                continue;
            }
        } else if arg.starts_with('-') && arg.len() > 1 && pattern.is_none() {
            for flag_ch in arg[1..].chars() {
                match flag_ch {
                    'i' => ignore_case = true,
                    'v' => invert = true,
                    'E' => extended = true,
                    'F' => fixed = true,
                    'n' => line_numbers = true,
                    'c' => count_only = true,
                    _ => {}
                }
            }
            i += 1;
            continue;
        } else if pattern.is_none() {
            pattern = Some(arg.to_owned());
        } else if file_arg.is_none() {
            file_arg = Some(arg.to_owned());
        }
        i += 1;
    }

    let Some(pat) = pattern else {
        return LineExecOutcome {
            exit_code: 1,
            output: vec!["Usage: grep [-i|-v|-E] <pattern> [file]".to_owned()],
            is_json: false,
            is_success: false,
            cleared: false,
        };
    };

    let input = match read_text_input(file_arg.as_deref(), stdin, files, "grep") {
        Ok(s) => s,
        Err(err) => {
            return LineExecOutcome {
                exit_code: 1,
                output: vec![err],
                is_json: false,
                is_success: false,
                cleared: false,
            };
        }
    };

    let regex_pat = if fixed {
        regex::escape(&pat)
    } else {
        pat.clone()
    };
    let compiled = match RegexBuilder::new(&regex_pat)
        .case_insensitive(ignore_case)
        .build()
    {
        Ok(r) => r,
        Err(err) if extended => {
            return LineExecOutcome {
                exit_code: 1,
                output: vec![format!("grep: invalid regex '{pat}': {err}")],
                is_json: false,
                is_success: false,
                cleared: false,
            };
        }
        Err(_) => RegexBuilder::new(&regex::escape(&pat))
            .case_insensitive(ignore_case)
            .build()
            .expect("escaped regex always compiles"),
    };

    let mut matched = Vec::new();
    for (idx, line) in input.lines().enumerate() {
        let is_match = compiled.is_match(line);
        if is_match != invert {
            if line_numbers {
                matched.push(format!("{}:{line}", idx + 1));
            } else {
                matched.push(line.to_owned());
            }
        }
    }

    if count_only {
        return LineExecOutcome {
            exit_code: 0,
            output: vec![matched.len().to_string()],
            is_json: false,
            is_success: false,
            cleared: false,
        };
    }

    let exit_code = if matched.is_empty() { 1 } else { 0 };
    LineExecOutcome {
        exit_code,
        output: matched,
        is_json: false,
        is_success: false,
        cleared: false,
    }
}

enum SedOp {
    Substitute {
        regex: regex::Regex,
        replacement: String,
        global: bool,
    },
    DeleteRange {
        start: usize,
        end: usize,
    },
}

fn parse_sed_script(script: &str) -> Result<Vec<SedOp>, String> {
    let mut ops = Vec::new();
    let trimmed = script.trim();
    if trimmed.is_empty() {
        return Ok(ops);
    }

    let mut rest = trimmed;
    while !rest.is_empty() {
        rest = rest.trim_start_matches([';', ' ', '\t']);
        if rest.is_empty() {
            break;
        }
        if let Some(after_s) = rest.strip_prefix('s') {
            let mut chars = after_s.chars();
            let Some(delim) = chars.next() else {
                return Err("sed: incomplete 's' command".to_owned());
            };
            let body: Vec<char> = chars.collect();
            let mut parts: Vec<String> = Vec::new();
            let mut cur = String::new();
            let mut idx = 0;
            let mut esc = false;
            while idx < body.len() {
                let c = body[idx];
                if esc {
                    if c == delim {
                        cur.push(c);
                    } else {
                        cur.push('\\');
                        cur.push(c);
                    }
                    esc = false;
                    idx += 1;
                    continue;
                }
                if c == '\\' {
                    esc = true;
                    idx += 1;
                    continue;
                }
                if c == delim {
                    parts.push(std::mem::take(&mut cur));
                    idx += 1;
                    if parts.len() == 2 {
                        break;
                    }
                    continue;
                }
                cur.push(c);
                idx += 1;
            }
            if parts.len() < 2 {
                return Err(format!("sed: unterminated 's' command in '{script}'"));
            }
            let mut flags = String::new();
            while idx < body.len() && body[idx] != ';' {
                flags.push(body[idx]);
                idx += 1;
            }
            let remaining: String = body[idx..].iter().collect();
            let global = flags.contains('g');
            let case_insensitive = flags.contains('i') || flags.contains('I');
            let regex = RegexBuilder::new(&parts[0])
                .case_insensitive(case_insensitive)
                .build()
                .map_err(|e| format!("sed: invalid pattern '{}': {e}", parts[0]))?;
            ops.push(SedOp::Substitute {
                regex,
                replacement: parts[1].clone(),
                global,
            });
            // Advance `rest` by matching remaining slice length from end
            let consumed = rest.len().saturating_sub(remaining.len());
            rest = &rest[consumed..];
        } else {
            let cmd_end = rest.find(';').unwrap_or(rest.len());
            let piece = rest[..cmd_end].trim();
            if let Some(addr) = piece.strip_suffix('d') {
                if let Some((a, b)) = addr.split_once(',') {
                    let start = a
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| format!("sed: invalid line range '{piece}'"))?;
                    let end = b
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| format!("sed: invalid line range '{piece}'"))?;
                    ops.push(SedOp::DeleteRange { start, end });
                } else {
                    let n = addr
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| format!("sed: invalid delete command '{piece}'"))?;
                    ops.push(SedOp::DeleteRange { start: n, end: n });
                }
            } else {
                return Err(format!(
                    "sed: unsupported command '{piece}'. Supported: s/a/b/[g], Nd, M,Nd."
                ));
            }
            rest = &rest[cmd_end..];
        }
    }

    Ok(ops)
}

fn exec_sed(args: &[String], stdin: Option<&str>, files: &[WorkspaceFile]) -> LineExecOutcome {
    let mut scripts: Vec<String> = Vec::new();
    let mut file_arg: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-e" => {
                if let Some(s) = args.get(i + 1) {
                    scripts.push(s.clone());
                    i += 2;
                    continue;
                }
            }
            "-E" | "-r" => {
                i += 1;
                continue;
            }
            other if other.starts_with('-') && scripts.is_empty() => {
                i += 1;
                continue;
            }
            other => {
                if scripts.is_empty() {
                    scripts.push(other.to_owned());
                } else if file_arg.is_none() {
                    file_arg = Some(other.to_owned());
                }
            }
        }
        i += 1;
    }

    if scripts.is_empty() {
        return LineExecOutcome {
            exit_code: 1,
            output: vec!["Usage: sed 's/a/b/[g]' [file]".to_owned()],
            is_json: false,
            is_success: false,
            cleared: false,
        };
    }

    let mut ops = Vec::new();
    for s in &scripts {
        match parse_sed_script(s) {
            Ok(parsed) => ops.extend(parsed),
            Err(err) => {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec![err],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
        }
    }

    let input = match read_text_input(file_arg.as_deref(), stdin, files, "sed") {
        Ok(s) => s,
        Err(err) => {
            return LineExecOutcome {
                exit_code: 1,
                output: vec![err],
                is_json: false,
                is_success: false,
                cleared: false,
            };
        }
    };

    let mut out = Vec::new();
    for (idx, line) in input.lines().enumerate() {
        let line_no = idx + 1;
        let mut current = line.to_owned();
        let mut deleted = false;
        for op in &ops {
            match op {
                SedOp::DeleteRange { start, end } => {
                    if line_no >= *start && line_no <= *end {
                        deleted = true;
                        break;
                    }
                }
                SedOp::Substitute {
                    regex,
                    replacement,
                    global,
                } => {
                    current = if *global {
                        regex
                            .replace_all(&current, replacement.as_str())
                            .into_owned()
                    } else {
                        regex.replace(&current, replacement.as_str()).into_owned()
                    };
                }
            }
        }
        if !deleted {
            out.push(current);
        }
    }

    LineExecOutcome {
        exit_code: 0,
        output: out,
        is_json: false,
        is_success: false,
        cleared: false,
    }
}

fn parse_cut_ranges(spec: &str) -> Result<Vec<(usize, Option<usize>)>, String> {
    let mut ranges = Vec::new();
    for part in spec.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some((a, b)) = p.split_once('-') {
            let start = if a.is_empty() {
                1
            } else {
                a.parse::<usize>()
                    .map_err(|_| format!("cut: invalid range '{p}'"))?
                    .max(1)
            };
            let end = if b.is_empty() {
                None
            } else {
                Some(
                    b.parse::<usize>()
                        .map_err(|_| format!("cut: invalid range '{p}'"))?,
                )
            };
            ranges.push((start, end));
        } else {
            let n = p
                .parse::<usize>()
                .map_err(|_| format!("cut: invalid field '{p}'"))?
                .max(1);
            ranges.push((n, Some(n)));
        }
    }
    if ranges.is_empty() {
        return Err("cut: field list cannot be empty".to_owned());
    }
    Ok(ranges)
}

fn cut_index_selected(one_based: usize, ranges: &[(usize, Option<usize>)]) -> bool {
    ranges
        .iter()
        .any(|(s, e)| one_based >= *s && e.is_none_or(|end| one_based <= end))
}

fn exec_cut(args: &[String], stdin: Option<&str>, files: &[WorkspaceFile]) -> LineExecOutcome {
    let mut delim = "\t".to_owned();
    let mut fields_spec: Option<String> = None;
    let mut chars_spec: Option<String> = None;
    let mut suppress_no_delim = false;
    let mut file_arg: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-d" {
            if let Some(d) = args.get(i + 1) {
                delim = d.clone();
                i += 2;
                continue;
            }
        } else if let Some(d) = a.strip_prefix("-d") {
            delim = d.to_owned();
        } else if a == "-f" {
            if let Some(f) = args.get(i + 1) {
                fields_spec = Some(f.clone());
                i += 2;
                continue;
            }
        } else if let Some(f) = a.strip_prefix("-f") {
            fields_spec = Some(f.to_owned());
        } else if a == "-c" {
            if let Some(c) = args.get(i + 1) {
                chars_spec = Some(c.clone());
                i += 2;
                continue;
            }
        } else if let Some(c) = a.strip_prefix("-c") {
            chars_spec = Some(c.to_owned());
        } else if a == "-s" {
            suppress_no_delim = true;
        } else if !a.starts_with('-') && file_arg.is_none() {
            file_arg = Some(a.to_owned());
        }
        i += 1;
    }

    let input = match read_text_input(file_arg.as_deref(), stdin, files, "cut") {
        Ok(s) => s,
        Err(err) => {
            return LineExecOutcome {
                exit_code: 1,
                output: vec![err],
                is_json: false,
                is_success: false,
                cleared: false,
            };
        }
    };

    if let Some(ref fspec) = fields_spec {
        let ranges = match parse_cut_ranges(fspec) {
            Ok(r) => r,
            Err(err) => {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec![err],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
        };
        let mut out = Vec::new();
        for line in input.lines() {
            if !line.contains(&delim) {
                if !suppress_no_delim {
                    out.push(line.to_owned());
                }
                continue;
            }
            let selected: Vec<&str> = line
                .split(&delim)
                .enumerate()
                .filter(|(idx, _)| cut_index_selected(idx + 1, &ranges))
                .map(|(_, part)| part)
                .collect();
            out.push(selected.join(&delim));
        }
        return LineExecOutcome {
            exit_code: 0,
            output: out,
            is_json: false,
            is_success: false,
            cleared: false,
        };
    }

    if let Some(ref cspec) = chars_spec {
        let ranges = match parse_cut_ranges(cspec) {
            Ok(r) => r,
            Err(err) => {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec![err],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
        };
        let out: Vec<String> = input
            .lines()
            .map(|line| {
                line.chars()
                    .enumerate()
                    .filter(|(idx, _)| cut_index_selected(idx + 1, &ranges))
                    .map(|(_, ch)| ch)
                    .collect()
            })
            .collect();
        return LineExecOutcome {
            exit_code: 0,
            output: out,
            is_json: false,
            is_success: false,
            cleared: false,
        };
    }

    LineExecOutcome {
        exit_code: 1,
        output: vec!["Usage: cut -d<delim> -f<n> [file]".to_owned()],
        is_json: false,
        is_success: false,
        cleared: false,
    }
}

fn exec_head(args: &[String], stdin: Option<&str>, files: &[WorkspaceFile]) -> LineExecOutcome {
    let mut count = 10usize;
    let mut file_arg: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-n" {
            if let Some(n) = args.get(i + 1).and_then(|s| s.parse::<usize>().ok()) {
                count = n;
                i += 2;
                continue;
            }
        } else if let Some(rest) = a.strip_prefix("-n")
            && let Ok(n) = rest.parse::<usize>()
        {
            count = n;
        } else if let Some(rest) = a.strip_prefix('-')
            && let Ok(n) = rest.parse::<usize>()
        {
            count = n;
        } else if !a.starts_with('-') && file_arg.is_none() {
            file_arg = Some(a.to_owned());
        }
        i += 1;
    }

    let input = match read_text_input(file_arg.as_deref(), stdin, files, "head") {
        Ok(s) => s,
        Err(err) => {
            return LineExecOutcome {
                exit_code: 1,
                output: vec![err],
                is_json: false,
                is_success: false,
                cleared: false,
            };
        }
    };

    LineExecOutcome {
        exit_code: 0,
        output: input.lines().take(count).map(str::to_owned).collect(),
        is_json: false,
        is_success: false,
        cleared: false,
    }
}

fn exec_tail(args: &[String], stdin: Option<&str>, files: &[WorkspaceFile]) -> LineExecOutcome {
    let mut count = 10usize;
    let mut from_start: Option<usize> = None;
    let mut file_arg: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-n" {
            if let Some(val) = args.get(i + 1) {
                if let Some(plus) = val.strip_prefix('+')
                    && let Ok(n) = plus.parse::<usize>()
                {
                    from_start = Some(n);
                } else if let Ok(n) = val.parse::<usize>() {
                    count = n;
                }
                i += 2;
                continue;
            }
        } else if let Some(rest) = a.strip_prefix("-n") {
            if let Some(plus) = rest.strip_prefix('+')
                && let Ok(n) = plus.parse::<usize>()
            {
                from_start = Some(n);
            } else if let Ok(n) = rest.parse::<usize>() {
                count = n;
            }
        } else if let Some(rest) = a.strip_prefix('-')
            && let Ok(n) = rest.parse::<usize>()
        {
            count = n;
        } else if !a.starts_with('-') && file_arg.is_none() {
            file_arg = Some(a.to_owned());
        }
        i += 1;
    }

    let input = match read_text_input(file_arg.as_deref(), stdin, files, "tail") {
        Ok(s) => s,
        Err(err) => {
            return LineExecOutcome {
                exit_code: 1,
                output: vec![err],
                is_json: false,
                is_success: false,
                cleared: false,
            };
        }
    };

    let all: Vec<&str> = input.lines().collect();
    let out: Vec<String> = if let Some(start_line) = from_start {
        all.into_iter()
            .skip(start_line.saturating_sub(1))
            .map(str::to_owned)
            .collect()
    } else {
        let skip = all.len().saturating_sub(count);
        all.into_iter().skip(skip).map(str::to_owned).collect()
    };

    LineExecOutcome {
        exit_code: 0,
        output: out,
        is_json: false,
        is_success: false,
        cleared: false,
    }
}

fn exec_wc(args: &[String], stdin: Option<&str>, files: &[WorkspaceFile]) -> LineExecOutcome {
    let mut show_lines = false;
    let mut show_words = false;
    let mut show_bytes = false;
    let mut file_arg: Option<String> = None;

    for arg in args {
        if arg.starts_with('-') && arg.len() > 1 {
            for ch in arg[1..].chars() {
                match ch {
                    'l' => show_lines = true,
                    'w' => show_words = true,
                    'c' | 'm' => show_bytes = true,
                    _ => {}
                }
            }
        } else if file_arg.is_none() {
            file_arg = Some(arg.clone());
        }
    }

    let input = match read_text_input(file_arg.as_deref(), stdin, files, "wc") {
        Ok(s) => s,
        Err(err) => {
            return LineExecOutcome {
                exit_code: 1,
                output: vec![err],
                is_json: false,
                is_success: false,
                cleared: false,
            };
        }
    };

    let lines = input.lines().count();
    let words = input.split_whitespace().count();
    let bytes = input.len();

    let text = match (show_lines, show_words, show_bytes) {
        (true, false, false) => format!("{lines}"),
        (false, true, false) => format!("{words}"),
        (false, false, true) => format!("{bytes}"),
        (false, false, false) => format!("{lines} {words} {bytes}"),
        _ => {
            let mut parts = Vec::new();
            if show_lines {
                parts.push(lines.to_string());
            }
            if show_words {
                parts.push(words.to_string());
            }
            if show_bytes {
                parts.push(bytes.to_string());
            }
            parts.join(" ")
        }
    };

    LineExecOutcome {
        exit_code: 0,
        output: vec![text],
        is_json: false,
        is_success: false,
        cleared: false,
    }
}

fn exec_jwt(args: &[String], stdin: Option<&str>) -> LineExecOutcome {
    let mut decode_header = false;
    let mut token_arg: Option<String> = None;

    for arg in args {
        match arg.as_str() {
            "--header" | "-H" => decode_header = true,
            "-h" | "--help" => {
                return LineExecOutcome {
                    exit_code: 0,
                    output: vec![
                        "jwt (pure-Rust base64url JWT decoder for SAP Business AI Platform sandbox)"
                            .to_owned(),
                        "Usage: jwt [--header] <token>  |  echo $TOKEN | jwt".to_owned(),
                    ],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
            other if !other.starts_with('-') && token_arg.is_none() => {
                token_arg = Some(other.to_owned());
            }
            _ => {}
        }
    }

    let raw = token_arg
        .or_else(|| stdin.map(str::to_owned))
        .unwrap_or_default();
    let cleaned = raw
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim_start_matches("Bearer ")
        .trim_start_matches("bearer ")
        .trim();

    if cleaned.is_empty() {
        return LineExecOutcome {
            exit_code: 1,
            output: vec!["Usage: jwt <token> or echo $TOKEN | jwt".to_owned()],
            is_json: false,
            is_success: false,
            cleared: false,
        };
    }

    let parts: Vec<&str> = cleaned.split('.').collect();
    if parts.len() < 2 {
        return LineExecOutcome {
            exit_code: 1,
            output: vec!["jwt: invalid JWT format (expected header.payload.signature)".to_owned()],
            is_json: false,
            is_success: false,
            cleared: false,
        };
    }

    let seg = if decode_header { parts[0] } else { parts[1] };
    let decoded_bytes = match URL_SAFE_NO_PAD.decode(seg.trim_end_matches('=')) {
        Ok(b) => b,
        Err(err) => {
            return LineExecOutcome {
                exit_code: 1,
                output: vec![format!("jwt: base64url decode error: {err}")],
                is_json: false,
                is_success: false,
                cleared: false,
            };
        }
    };
    let decoded_str = match String::from_utf8(decoded_bytes) {
        Ok(s) => s,
        Err(err) => {
            return LineExecOutcome {
                exit_code: 1,
                output: vec![format!("jwt: invalid UTF-8 payload: {err}")],
                is_json: false,
                is_success: false,
                cleared: false,
            };
        }
    };
    let parsed: Value = match serde_json::from_str(&decoded_str) {
        Ok(v) => v,
        Err(err) => {
            return LineExecOutcome {
                exit_code: 1,
                output: vec![format!("jwt: invalid JSON payload: {err}")],
                is_json: false,
                is_success: false,
                cleared: false,
            };
        }
    };

    LineExecOutcome {
        exit_code: 0,
        output: json_lines(&parsed),
        is_json: true,
        is_success: false,
        cleared: false,
    }
}

fn expand_tr_set(spec: &str) -> Vec<char> {
    let mut out = Vec::new();
    let chars: Vec<char> = spec.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let rest: String = chars[i..].iter().collect();
        if rest.starts_with("[:lower:]") {
            out.extend('a'..='z');
            i += "[:lower:]".len();
            continue;
        }
        if rest.starts_with("[:upper:]") {
            out.extend('A'..='Z');
            i += "[:upper:]".len();
            continue;
        }
        if rest.starts_with("[:digit:]") {
            out.extend('0'..='9');
            i += "[:digit:]".len();
            continue;
        }
        if rest.starts_with("[:space:]") {
            out.extend([' ', '\t', '\n', '\r']);
            i += "[:space:]".len();
            continue;
        }
        let ch = if chars[i] == '\\' && i + 1 < chars.len() {
            i += 1;
            match chars[i] {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                other => other,
            }
        } else {
            chars[i]
        };
        if i + 2 < chars.len() && chars[i + 1] == '-' {
            let end_ch = chars[i + 2];
            if ch <= end_ch {
                for c in ch..=end_ch {
                    out.push(c);
                }
                i += 3;
                continue;
            }
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn exec_tr(args: &[String], stdin: Option<&str>) -> LineExecOutcome {
    let mut delete = false;
    let mut squeeze = false;
    let mut sets: Vec<String> = Vec::new();

    for arg in args {
        if arg.starts_with('-') && sets.is_empty() {
            for ch in arg[1..].chars() {
                match ch {
                    'd' => delete = true,
                    's' => squeeze = true,
                    _ => {}
                }
            }
        } else {
            sets.push(arg.clone());
        }
    }

    if sets.is_empty() || (!delete && !squeeze && sets.len() < 2) {
        return LineExecOutcome {
            exit_code: 1,
            output: vec!["Usage: tr [-d|-s] <set1> [set2]".to_owned()],
            is_json: false,
            is_success: false,
            cleared: false,
        };
    }

    let input = stdin.unwrap_or("");
    let set1 = expand_tr_set(&sets[0]);
    let set2 = sets.get(1).map(|s| expand_tr_set(s)).unwrap_or_default();

    let mut transformed = String::with_capacity(input.len());
    for ch in input.chars() {
        if delete {
            if !set1.contains(&ch) {
                transformed.push(ch);
            }
        } else if !set2.is_empty() {
            if let Some(pos) = set1.iter().position(|&c| c == ch) {
                let rep = set2.get(pos).or_else(|| set2.last()).copied().unwrap_or(ch);
                transformed.push(rep);
            } else {
                transformed.push(ch);
            }
        } else {
            transformed.push(ch);
        }
    }

    let final_str = if squeeze {
        let squeeze_set = if !set2.is_empty() { &set2 } else { &set1 };
        let mut squeezed = String::with_capacity(transformed.len());
        let mut prev: Option<char> = None;
        for ch in transformed.chars() {
            if prev == Some(ch) && squeeze_set.contains(&ch) {
                continue;
            }
            squeezed.push(ch);
            prev = Some(ch);
        }
        squeezed
    } else {
        transformed
    };

    LineExecOutcome {
        exit_code: 0,
        output: final_str.lines().map(str::to_owned).collect(),
        is_json: false,
        is_success: false,
        cleared: false,
    }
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

fn resolve_subaccount<'a>(topology: &'a PlatformTopology, target: &str) -> Option<&'a Subaccount> {
    topology
        .subaccounts
        .iter()
        .find(|s| s.id == target || s.name == target || s.subdomain == target || s.guid() == target)
        .or_else(|| {
            if target.eq_ignore_ascii_case("trial") || target.eq_ignore_ascii_case("dev-sandbox") {
                topology
                    .subaccounts
                    .iter()
                    .find(|s| s.id == "dev-sandbox")
                    .or_else(|| topology.subaccounts.first())
            } else {
                None
            }
        })
}

fn resolve_subaccount_mut<'a>(
    topology: &'a mut PlatformTopology,
    target: &str,
) -> Option<&'a mut Subaccount> {
    let idx = topology
        .subaccounts
        .iter()
        .position(|s| {
            s.id == target || s.name == target || s.subdomain == target || s.guid() == target
        })
        .or_else(|| {
            if target.eq_ignore_ascii_case("trial") || target.eq_ignore_ascii_case("dev-sandbox") {
                topology
                    .subaccounts
                    .iter()
                    .position(|s| s.id == "dev-sandbox")
                    .or(if topology.subaccounts.is_empty() {
                        None
                    } else {
                        Some(0)
                    })
            } else {
                None
            }
        })?;
    topology.subaccounts.get_mut(idx)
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
                "  btp target [--global-account <id>] [--subaccount <id|trial>]".to_owned(),
                "  btp get accounts/global-account | accounts/subaccount | accounts/directory".to_owned(),
                "  btp list --help | accounts/available-region | accounts/subaccount | accounts/directory".to_owned(),
                "  btp list accounts/entitlement | accounts/environment-instance | accounts/subscription".to_owned(),
                "  btp list security/role | security/role-collection | security/user | security/trust".to_owned(),
                "  btp list services/offering | services/plan | services/instance | services/binding".to_owned(),
                "  btp create accounts/subaccount --display-name <name> --region <region> --subdomain <subd>".to_owned(),
                "  btp create accounts/directory --display-name <name> [--parent <id>]".to_owned(),
                "  btp delete accounts/directory <id-or-guid> | accounts/subaccount <id-or-guid>".to_owned(),
                "  btp assign accounts/entitlement --to-subaccount <id> --for-service <svc> --plan <plan> --amount <n>".to_owned(),
                "  btp create security/role-collection <name> [--description \"...\"] [--subaccount <id>]".to_owned(),
                "  btp assign security/role-collection <name> --to-user <email> [--of-idp <idp>] [--role <role>]".to_owned(),
                "  btp add security/role <role> --to-role-collection <name> [--subaccount <id>]".to_owned(),
                "  btp create services/instance --name <name> --offering-name <svc> --plan-name <plan>".to_owned(),
                "  btp enable autocomplete".to_owned(),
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
                && let Some(found) = resolve_subaccount(topology, sub)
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
                if let Some(found) = resolve_subaccount(topology, sa) {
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
        "enable" => {
            let feature = args.get(1).map(String::as_str).unwrap_or("");
            if feature == "autocomplete" {
                return (
                    0,
                    vec![
                        "Shell Tab autocompletion is already active in the SAP Business AI Platform CLI sandbox.".to_owned(),
                        "Press Tab while typing `btp`, `cf`, `curl`, `jq`, `kubectl`, `hana-cli`, or `aem` commands to complete targets, subaccounts, apps, and workspace files.".to_owned(),
                    ],
                    false,
                );
            }
            (
                1,
                vec![format!(
                    "Unsupported 'btp enable' target '{feature}'. Supported: autocomplete."
                )],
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
                            "directoriesCount": topology.directories.len(),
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
                            format!("Directories:         {}", topology.directories.len()),
                        ],
                        false,
                    )
                }
                "accounts/subaccount" => {
                    let target = flag_value(&args[2..], &["--subaccount", "-sa"])
                        .or_else(|| {
                            args.get(2)
                                .filter(|a| !a.starts_with('-'))
                                .map(String::as_str)
                        })
                        .unwrap_or(&topology.target.subaccount_id);
                    let Some(sub) = resolve_subaccount(topology, target) else {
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
                "accounts/directory" => {
                    let target =
                        flag_value(&args[2..], &["--directory", "--id", "-d"]).or_else(|| {
                            args.get(2)
                                .filter(|a| !a.starts_with('-'))
                                .map(String::as_str)
                        });
                    let found = match target {
                        Some(t) => topology
                            .directories
                            .iter()
                            .find(|d| d.id == t || d.name == t || d.guid() == t),
                        None => topology.directories.first(),
                    };
                    let Some(dir) = found else {
                        return (
                            1,
                            vec![format!(
                                "Directory '{}' not found.",
                                target.unwrap_or("(default)")
                            )],
                            false,
                        );
                    };
                    if want_json {
                        let doc = directory_to_cis_json(dir, &ga_guid, &actor);
                        return (0, json_lines(&doc), true);
                    }
                    (
                        0,
                        vec![
                            format!("Directory ID:    {}", dir.id),
                            format!("GUID:            {}", dir.guid()),
                            format!("Display Name:    {}", dir.name),
                            format!(
                                "Parent:          {}",
                                dir.parent_id.as_deref().unwrap_or(&ga_guid)
                            ),
                            format!("Subaccounts:     {}", dir.subaccount_ids.len()),
                        ],
                        false,
                    )
                }
                _ => (
                    1,
                    vec![format!(
                        "Unsupported 'btp get' resource '{resource}'. Try 'btp get accounts/global-account', 'accounts/subaccount', or 'accounts/directory'."
                    )],
                    false,
                ),
            }
        }
        "list" => {
            let resource = args.get(1).map(String::as_str).unwrap_or("--help");
            match resource {
                "" | "--help" | "-h" | "help" => (
                    0,
                    vec![
                        "Supported `btp list` targets on SAP Business AI Platform:".to_owned(),
                        "  accounts/available-region       List available regions / datacenters".to_owned(),
                        "  accounts/directory              List directories in the global account".to_owned(),
                        "  accounts/subaccount             List subaccounts in the global account".to_owned(),
                        "  accounts/entitlement            List service entitlements for a subaccount".to_owned(),
                        "  accounts/environment-instance   List Cloud Foundry & Kyma environment instances".to_owned(),
                        "  accounts/subscription           List subscribed SaaS applications".to_owned(),
                        "  security/role                   List security roles in the subaccount".to_owned(),
                        "  security/role-collection        List security role collections".to_owned(),
                        "  security/user                   List users in the subaccount".to_owned(),
                        "  security/trust                  List trust / identity provider configurations".to_owned(),
                        "  services/offering               List available service offerings".to_owned(),
                        "  services/plan                   List available service plans".to_owned(),
                        "  services/instance               List provisioned service instances".to_owned(),
                        "  services/binding                List service bindings & keys".to_owned(),
                    ],
                    false,
                ),
                "accounts/available-region" | "accounts/available-regions" => {
                    let datacenters = vec![
                        json!({
                            "region": "eu10",
                            "name": "cf-eu10",
                            "displayName": "Europe (Frankfurt)",
                            "iaasProvider": "AWS",
                            "environment": "cloudfoundry",
                            "supportsTrial": true,
                            "domain": "cfapps.eu10.hana.ondemand.com",
                            "geoAccess": "GLOBAL"
                        }),
                        json!({
                            "region": "us10",
                            "name": "cf-us10",
                            "displayName": "US East (VA)",
                            "iaasProvider": "AWS",
                            "environment": "cloudfoundry",
                            "supportsTrial": true,
                            "domain": "cfapps.us10.hana.ondemand.com",
                            "geoAccess": "GLOBAL"
                        }),
                        json!({
                            "region": "ap21",
                            "name": "cf-ap21",
                            "displayName": "Singapore",
                            "iaasProvider": "AZURE",
                            "environment": "cloudfoundry",
                            "supportsTrial": false,
                            "domain": "cfapps.ap21.hana.ondemand.com",
                            "geoAccess": "GLOBAL"
                        }),
                        json!({
                            "region": "eu20",
                            "name": "cf-eu20",
                            "displayName": "Europe (Netherlands)",
                            "iaasProvider": "AZURE",
                            "environment": "cloudfoundry",
                            "supportsTrial": false,
                            "domain": "cfapps.eu20.hana.ondemand.com",
                            "geoAccess": "GLOBAL"
                        }),
                    ];
                    if want_json {
                        let doc = json!({
                            "globalAccountGUID": ga_guid,
                            "datacenters": datacenters
                        });
                        return (0, json_lines(&doc), true);
                    }
                    let mut lines = vec![format!(
                        "{:<10} {:<12} {:<24} {:<10} {}",
                        "REGION", "NAME", "DISPLAY NAME", "PROVIDER", "ENVIRONMENT"
                    )];
                    for dc in &datacenters {
                        lines.push(format!(
                            "{:<10} {:<12} {:<24} {:<10} {}",
                            dc["region"].as_str().unwrap_or(""),
                            dc["name"].as_str().unwrap_or(""),
                            dc["displayName"].as_str().unwrap_or(""),
                            dc["iaasProvider"].as_str().unwrap_or(""),
                            dc["environment"].as_str().unwrap_or("")
                        ));
                    }
                    (0, lines, false)
                }
                "accounts/directory" | "accounts/directories" => {
                    if want_json {
                        let items: Vec<Value> = topology
                            .directories
                            .iter()
                            .map(|d| directory_to_cis_json(d, &ga_guid, &actor))
                            .collect();
                        let doc = json!({
                            "globalAccountGUID": ga_guid,
                            "directories": items
                        });
                        return (0, json_lines(&doc), true);
                    }
                    let mut lines = vec![format!(
                        "{:<38} {:<24} {:<18} {}",
                        "GUID", "DISPLAY NAME", "PARENT", "SUBACCOUNTS"
                    )];
                    for d in &topology.directories {
                        lines.push(format!(
                            "{:<38} {:<24} {:<18} {}",
                            d.guid(),
                            d.name,
                            d.parent_id.as_deref().unwrap_or(&ga_guid),
                            d.subaccount_ids.len()
                        ));
                    }
                    (0, lines, false)
                }
                "accounts/environment-instance" | "accounts/environment-instances" => {
                    let target_sa = flag_value(&args[2..], &["--subaccount", "-sa"])
                        .unwrap_or(&topology.target.subaccount_id);
                    let Some(sub) = resolve_subaccount(topology, target_sa) else {
                        return (
                            1,
                            vec![format!("Subaccount '{target_sa}' not found.")],
                            false,
                        );
                    };
                    let mut env_instances = Vec::new();
                    if let Some(ref org) = sub.cf_org {
                        let env_guid = deterministic_uuid(&format!("env-cf:{}:{}", sub.id, org.id));
                        env_instances.push(json!({
                            "id": env_guid,
                            "name": org.name,
                            "environmentType": "cloudfoundry",
                            "serviceName": "cloudfoundry",
                            "planName": "standard",
                            "landscapeLabel": format!("cf-{}", sub.region),
                            "labels": format!("{{\"API Endpoint\":\"{}\",\"Org Name\":\"{}\"}}", org.api_endpoint, org.name),
                            "dashboardUrl": org.api_endpoint,
                            "subaccountGUID": sub.guid(),
                            "state": "OK",
                            "displayName": "Cloud Foundry runtime on SAP platform"
                        }));
                    }
                    let kyma_guid = deterministic_uuid(&format!("env-kyma:{}", sub.id));
                    env_instances.push(json!({
                        "id": kyma_guid,
                        "name": format!("kyma-{}", sub.name),
                        "environmentType": "kyma",
                        "serviceName": "kymaruntime",
                        "planName": "trial",
                        "landscapeLabel": format!("kyma-{}", sub.region),
                        "labels": format!("{{\"KubeconfigURL\":\"https://kyma.{}.sandbox.ondemand.com/kubeconfig\",\"Namespaces\":\"{}\"}}", sub.region, sub.kyma_namespaces.len().max(1)),
                        "dashboardUrl": format!("https://dashboard.{}.sandbox.kyma.ondemand.com", sub.region),
                        "subaccountGUID": sub.guid(),
                        "state": "OK",
                        "displayName": "Kyma runtime on SAP platform"
                    }));
                    if want_json {
                        let doc = json!({
                            "subaccountGUID": sub.guid(),
                            "environmentInstances": env_instances
                        });
                        return (0, json_lines(&doc), true);
                    }
                    let mut lines = vec![format!(
                        "{:<38} {:<18} {:<14} {:<12} {}",
                        "ID", "NAME", "ENVIRONMENT", "LANDSCAPE", "STATE"
                    )];
                    for env in &env_instances {
                        lines.push(format!(
                            "{:<38} {:<18} {:<14} {:<12} {}",
                            env["id"].as_str().unwrap_or(""),
                            env["name"].as_str().unwrap_or(""),
                            env["environmentType"].as_str().unwrap_or(""),
                            env["landscapeLabel"].as_str().unwrap_or(""),
                            env["state"].as_str().unwrap_or("")
                        ));
                    }
                    (0, lines, false)
                }
                "accounts/subscription" | "accounts/subscriptions" => {
                    let target_sa = flag_value(&args[2..], &["--subaccount", "-sa"])
                        .unwrap_or(&topology.target.subaccount_id);
                    let Some(sub) = resolve_subaccount(topology, target_sa) else {
                        return (
                            1,
                            vec![format!("Subaccount '{target_sa}' not found.")],
                            false,
                        );
                    };
                    let apps = vec![
                        json!({
                            "appName": "sapappstudio",
                            "commercialAppName": "sapappstudio",
                            "displayName": "SAP Business Application Studio",
                            "planName": "standard-edition",
                            "state": "SUBSCRIBED",
                            "subscriptionUrl": format!("https://{}.eu10cf.applicationstudio.cloud.sap", sub.subdomain),
                            "subaccountGUID": sub.guid()
                        }),
                        json!({
                            "appName": "portal",
                            "commercialAppName": "SAPLaunchpad",
                            "displayName": "SAP Build Work Zone, standard edition",
                            "planName": "standard",
                            "state": "SUBSCRIBED",
                            "subscriptionUrl": format!("https://{}.launchpad.cfapps.{}.hana.ondemand.com", sub.subdomain, sub.region),
                            "subaccountGUID": sub.guid()
                        }),
                        json!({
                            "appName": "ai-launchpad",
                            "commercialAppName": "ai-launchpad",
                            "displayName": "SAP AI Launchpad",
                            "planName": "standard",
                            "state": "SUBSCRIBED",
                            "subscriptionUrl": format!("https://{}.ai-launchpad.prod.{}-aws.apps.ml.hana.ondemand.com", sub.subdomain, sub.region),
                            "subaccountGUID": sub.guid()
                        }),
                    ];
                    if want_json {
                        let doc = json!({
                            "subaccountGUID": sub.guid(),
                            "applications": apps
                        });
                        return (0, json_lines(&doc), true);
                    }
                    let mut lines = vec![format!(
                        "{:<18} {:<42} {:<18} {}",
                        "APP NAME", "DISPLAY NAME", "PLAN", "STATE"
                    )];
                    for app in &apps {
                        lines.push(format!(
                            "{:<18} {:<42} {:<18} {}",
                            app["appName"].as_str().unwrap_or(""),
                            app["displayName"].as_str().unwrap_or(""),
                            app["planName"].as_str().unwrap_or(""),
                            app["state"].as_str().unwrap_or("")
                        ));
                    }
                    (0, lines, false)
                }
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
                    let target_sa =
                        flag_value(&args[2..], &["--for-subaccount", "--subaccount", "-sa"])
                            .unwrap_or(&topology.target.subaccount_id);
                    let Some(sub) = resolve_subaccount(topology, target_sa) else {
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
                "security/role" | "security/roles" => {
                    let target_sa = flag_value(&args[2..], &["--subaccount", "-sa"])
                        .unwrap_or(&topology.target.subaccount_id);
                    let Some(sub) = resolve_subaccount(topology, target_sa) else {
                        return (
                            1,
                            vec![format!("Subaccount '{target_sa}' not found.")],
                            false,
                        );
                    };
                    let roles = vec![
                        json!({
                            "name": "Subaccount Administrator",
                            "roleTemplateName": "Subaccount_Admin",
                            "roleTemplateAppId": "cis-local!b2",
                            "description": "Full administrative access to the subaccount on SAP Business AI Platform"
                        }),
                        json!({
                            "name": "Subaccount Viewer",
                            "roleTemplateName": "Subaccount_Viewer",
                            "roleTemplateAppId": "cis-local!b2",
                            "description": "Read-only access to subaccount configuration"
                        }),
                        json!({
                            "name": "Destination Administrator",
                            "roleTemplateName": "Destination_Administrator",
                            "roleTemplateAppId": "destination-xsappname!b62",
                            "description": "Manage Destination service on SAP platform entries"
                        }),
                        json!({
                            "name": "Bookshop Admin",
                            "roleTemplateName": "Admin",
                            "roleTemplateAppId": "bookshop-app!t1",
                            "description": "Administrative access to Bookshop CAP application"
                        }),
                    ];
                    if want_json {
                        let doc = json!({
                            "subaccountGUID": sub.guid(),
                            "roles": roles
                        });
                        return (0, json_lines(&doc), true);
                    }
                    let mut lines = vec![format!(
                        "{:<28} {:<26} {}",
                        "NAME", "ROLE TEMPLATE", "APPLICATION"
                    )];
                    for r in &roles {
                        lines.push(format!(
                            "{:<28} {:<26} {}",
                            r["name"].as_str().unwrap_or(""),
                            r["roleTemplateName"].as_str().unwrap_or(""),
                            r["roleTemplateAppId"].as_str().unwrap_or("")
                        ));
                    }
                    (0, lines, false)
                }
                "security/role-collection" | "security/role-collections" => {
                    let target_sa = flag_value(&args[2..], &["--subaccount", "-sa"])
                        .unwrap_or(&topology.target.subaccount_id);
                    let Some(sub) = resolve_subaccount(topology, target_sa) else {
                        return (
                            1,
                            vec![format!("Subaccount '{target_sa}' not found.")],
                            false,
                        );
                    };
                    let collections: Vec<Value> = sub
                        .role_collections
                        .iter()
                        .map(|rc| {
                            json!({
                                "name": rc.name,
                                "description": rc.description,
                                "isReadOnly": rc.is_read_only,
                                "roleReferences": rc.roles,
                                "users": rc.users
                            })
                        })
                        .collect();
                    if want_json {
                        let doc = json!({
                            "subaccountGUID": sub.guid(),
                            "roleCollections": collections
                        });
                        return (0, json_lines(&doc), true);
                    }
                    let mut lines = vec![format!(
                        "{:<38} {:<10} {:<24} {}",
                        "ROLE COLLECTION", "READ ONLY", "USERS", "DESCRIPTION"
                    )];
                    for rc in &sub.role_collections {
                        let users_col = if rc.users.is_empty() {
                            "-".to_owned()
                        } else {
                            rc.users.join(", ")
                        };
                        lines.push(format!(
                            "{:<38} {:<10} {:<24} {}",
                            rc.name, rc.is_read_only, users_col, rc.description
                        ));
                    }
                    (0, lines, false)
                }
                "security/user" | "security/users" => {
                    let target_sa = flag_value(&args[2..], &["--subaccount", "-sa"])
                        .unwrap_or(&topology.target.subaccount_id);
                    let Some(sub) = resolve_subaccount(topology, target_sa) else {
                        return (
                            1,
                            vec![format!("Subaccount '{target_sa}' not found.")],
                            false,
                        );
                    };
                    let mut user_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
                    for default_u in [
                        topology.target.user.as_str(),
                        "admin@sap.example",
                        "viewer@sap.example",
                    ] {
                        user_map.entry(default_u.to_owned()).or_default();
                    }
                    for rc in &sub.role_collections {
                        for u in &rc.users {
                            let entry = user_map.entry(u.clone()).or_default();
                            if !entry.contains(&rc.name) {
                                entry.push(rc.name.clone());
                            }
                        }
                    }
                    let users: Vec<Value> = user_map
                        .iter()
                        .map(|(email, rcs)| {
                            json!({
                                "userName": email,
                                "email": email,
                                "origin": "sap.default",
                                "roleCollections": rcs
                            })
                        })
                        .collect();
                    if want_json {
                        let doc = json!({
                            "subaccountGUID": sub.guid(),
                            "users": users
                        });
                        return (0, json_lines(&doc), true);
                    }
                    let mut lines = vec![format!(
                        "{:<28} {:<14} {}",
                        "USER NAME", "ORIGIN", "ROLE COLLECTIONS"
                    )];
                    for (email, rcs) in &user_map {
                        lines.push(format!(
                            "{:<28} {:<14} {}",
                            email,
                            "sap.default",
                            rcs.join(", ")
                        ));
                    }
                    (0, lines, false)
                }
                "security/trust" | "security/trust-configuration" | "security/trust-configurations" => {
                    let target_sa = flag_value(&args[2..], &["--subaccount", "-sa"])
                        .unwrap_or(&topology.target.subaccount_id);
                    let Some(sub) = resolve_subaccount(topology, target_sa) else {
                        return (
                            1,
                            vec![format!("Subaccount '{target_sa}' not found.")],
                            false,
                        );
                    };
                    let trusts = vec![
                        json!({
                            "originKey": "sap.default",
                            "name": "sap.default",
                            "description": "Default Identity Provider on SAP Business AI Platform",
                            "domain": format!("{}.authentication.{}.hana.ondemand.com", sub.subdomain, sub.region),
                            "protocol": "OpenID Connect",
                            "status": "ACTIVE"
                        }),
                        json!({
                            "originKey": "sap.custom",
                            "name": "SAP Cloud Identity Services",
                            "description": "SAP Cloud Identity Services — Identity Authentication sandbox tenant",
                            "domain": "sandbox.accounts.ondemand.com",
                            "protocol": "OpenID Connect",
                            "status": "ACTIVE"
                        }),
                    ];
                    if want_json {
                        let doc = json!({
                            "subaccountGUID": sub.guid(),
                            "trustConfigurations": trusts
                        });
                        return (0, json_lines(&doc), true);
                    }
                    let mut lines = vec![format!(
                        "{:<16} {:<30} {:<16} {}",
                        "ORIGIN KEY", "NAME", "PROTOCOL", "STATUS"
                    )];
                    for t in &trusts {
                        lines.push(format!(
                            "{:<16} {:<30} {:<16} {}",
                            t["originKey"].as_str().unwrap_or(""),
                            t["name"].as_str().unwrap_or(""),
                            t["protocol"].as_str().unwrap_or(""),
                            t["status"].as_str().unwrap_or("")
                        ));
                    }
                    (0, lines, false)
                }
                "services/offering" | "services/offerings" => {
                    let target_sa = flag_value(&args[2..], &["--subaccount", "-sa"])
                        .unwrap_or(&topology.target.subaccount_id);
                    let Some(sub) = resolve_subaccount(topology, target_sa) else {
                        return (
                            1,
                            vec![format!("Subaccount '{target_sa}' not found.")],
                            false,
                        );
                    };
                    let mut seen: BTreeMap<String, String> = BTreeMap::new();
                    seen.insert("cis".to_owned(), service_display_name("cis"));
                    for e in &sub.entitlements {
                        seen.entry(e.service_name.clone())
                            .or_insert_with(|| e.service_display_name.clone());
                    }
                    let offerings: Vec<Value> = seen
                        .iter()
                        .map(|(name, display)| {
                            json!({
                                "id": deterministic_uuid(&format!("offering:{name}")),
                                "name": name,
                                "displayName": display,
                                "catalogName": name,
                                "ready": true
                            })
                        })
                        .collect();
                    if want_json {
                        let doc = json!({
                            "subaccountGUID": sub.guid(),
                            "offerings": offerings
                        });
                        return (0, json_lines(&doc), true);
                    }
                    let mut lines = vec![format!(
                        "{:<24} {:<8} {}",
                        "OFFERING", "READY", "DISPLAY NAME"
                    )];
                    for (name, display) in seen {
                        lines.push(format!("{:<24} {:<8} {}", name, "true", display));
                    }
                    (0, lines, false)
                }
                "services/plan" | "services/plans" => {
                    let target_sa = flag_value(&args[2..], &["--subaccount", "-sa"])
                        .unwrap_or(&topology.target.subaccount_id);
                    let offering_filter = flag_value(&args[2..], &["--offering-name", "--offering"]);
                    let Some(sub) = resolve_subaccount(topology, target_sa) else {
                        return (
                            1,
                            vec![format!("Subaccount '{target_sa}' not found.")],
                            false,
                        );
                    };
                    let mut plan_rows: Vec<(String, String, String)> = vec![
                        (
                            "cis".to_owned(),
                            "local".to_owned(),
                            service_display_name("cis"),
                        ),
                        (
                            "cis".to_owned(),
                            "central".to_owned(),
                            service_display_name("cis"),
                        ),
                    ];
                    for e in &sub.entitlements {
                        plan_rows.push((
                            e.service_name.clone(),
                            e.plan.clone(),
                            e.service_display_name.clone(),
                        ));
                    }
                    if let Some(filter) = offering_filter {
                        plan_rows.retain(|(o, _, _)| o.eq_ignore_ascii_case(filter));
                    }
                    let plans: Vec<Value> = plan_rows
                        .iter()
                        .map(|(offering, plan, display)| {
                            json!({
                                "id": deterministic_uuid(&format!("plan:{offering}:{plan}")),
                                "name": plan,
                                "offeringName": offering,
                                "displayName": format!("{display} ({plan})"),
                                "free": plan == "lite" || plan == "trial" || plan == "local",
                                "ready": true
                            })
                        })
                        .collect();
                    if want_json {
                        let doc = json!({
                            "subaccountGUID": sub.guid(),
                            "plans": plans
                        });
                        return (0, json_lines(&doc), true);
                    }
                    let mut lines = vec![format!(
                        "{:<24} {:<16} {}",
                        "OFFERING", "PLAN", "DISPLAY NAME"
                    )];
                    for (offering, plan, display) in plan_rows {
                        lines.push(format!("{:<24} {:<16} {}", offering, plan, display));
                    }
                    (0, lines, false)
                }
                "services/binding" | "services/bindings" => {
                    let target_sa = flag_value(&args[2..], &["--subaccount", "-sa"])
                        .unwrap_or(&topology.target.subaccount_id);
                    let Some(sub) = resolve_subaccount(topology, target_sa) else {
                        return (
                            1,
                            vec![format!("Subaccount '{target_sa}' not found.")],
                            false,
                        );
                    };
                    let mut bindings = Vec::new();
                    if let Some(space) = topology.active_space() {
                        for b in &space.service_bindings {
                            bindings.push(json!({
                                "id": deterministic_uuid(&format!("binding:{}:{}", b.app_name, b.service_instance)),
                                "name": b.binding_name,
                                "serviceInstanceName": b.service_instance,
                                "appName": b.app_name,
                                "type": "app-binding",
                                "ready": true
                            }));
                        }
                        for k in &space.service_keys {
                            bindings.push(json!({
                                "id": deterministic_uuid(&format!("service-key:{}:{}", k.service_instance, k.key_name)),
                                "name": k.key_name,
                                "serviceInstanceName": k.service_instance,
                                "appName": Value::Null,
                                "type": "service-key",
                                "ready": true
                            }));
                        }
                    }
                    if want_json {
                        let doc = json!({
                            "subaccountGUID": sub.guid(),
                            "bindings": bindings
                        });
                        return (0, json_lines(&doc), true);
                    }
                    let mut lines = vec![format!(
                        "{:<28} {:<22} {:<18} {}",
                        "NAME", "SERVICE INSTANCE", "APP", "TYPE"
                    )];
                    for b in &bindings {
                        lines.push(format!(
                            "{:<28} {:<22} {:<18} {}",
                            b["name"].as_str().unwrap_or(""),
                            b["serviceInstanceName"].as_str().unwrap_or(""),
                            b["appName"].as_str().unwrap_or("-"),
                            b["type"].as_str().unwrap_or("")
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
                    vec![format!(
                        "Unsupported 'btp list' target '{other}'. Run 'btp list --help' to see supported targets."
                    )],
                    false,
                ),
            }
        }
        "create" => {
            let resource = args.get(1).map(String::as_str).unwrap_or("");
            match resource {
                "accounts/directory" => {
                    let display_name = flag_value(&args[2..], &["--display-name", "--name"])
                        .unwrap_or("New Directory");
                    let parent_id = flag_value(&args[2..], &["--parent"])
                        .map(str::to_owned)
                        .or_else(|| Some(ga_guid.clone()));
                    let slug = display_name
                        .to_ascii_lowercase()
                        .replace(|c: char| !c.is_ascii_alphanumeric(), "-")
                        .trim_matches('-')
                        .to_owned();
                    let guid = deterministic_uuid(&format!(
                        "btp-directory:{}:{}",
                        slug,
                        topology.directories.len()
                    ));
                    let created = Directory {
                        id: guid.clone(),
                        name: display_name.to_owned(),
                        parent_id,
                        subaccount_ids: Vec::new(),
                    };
                    let doc = directory_to_cis_json(&created, &ga_guid, &actor);
                    topology.directories.push(created);
                    topology.record_audit(
                        actor,
                        "btp.create.directory",
                        guid.clone(),
                        "SUCCESS",
                        format!("Created directory '{display_name}'"),
                    );
                    if want_json {
                        return (0, json_lines(&doc), true);
                    }
                    (
                        0,
                        vec![format!(
                            "Created directory '{display_name}' (guid: {guid}) on SAP Business AI Platform."
                        )],
                        false,
                    )
                }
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
                            service_keys: Vec::new(),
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
                        role_collections: Vec::new(),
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
                            mapped_org: None,
                            mapped_space: None,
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
                "security/role-collection" | "security/role-collections" => {
                    let target_sa = flag_value(&args[2..], &["--subaccount", "-sa"])
                        .unwrap_or(&topology.target.subaccount_id)
                        .to_owned();
                    let description = flag_value(&args[2..], &["--description", "-d"])
                        .unwrap_or("Custom role collection on SAP Business AI Platform")
                        .to_owned();
                    let pos = positional_args(
                        &args[2..],
                        &["--description", "-d", "--subaccount", "-sa", "--name"],
                    );
                    let name = flag_value(&args[2..], &["--name"])
                        .or_else(|| pos.first().copied());
                    let Some(name) = name else {
                        return (
                            1,
                            vec![
                                "Usage: btp create security/role-collection <name> [--description \"...\"] [--subaccount <id>]"
                                    .to_owned(),
                            ],
                            false,
                        );
                    };
                    let Some(sub) = resolve_subaccount_mut(topology, &target_sa) else {
                        return (
                            1,
                            vec![format!("Subaccount '{target_sa}' not found.")],
                            false,
                        );
                    };
                    if sub
                        .role_collections
                        .iter()
                        .any(|rc| rc.name.eq_ignore_ascii_case(name))
                    {
                        return (
                            1,
                            vec![format!(
                                "Role collection '{name}' already exists in subaccount '{}'.",
                                sub.id
                            )],
                            false,
                        );
                    }
                    sub.role_collections.push(RoleCollectionRecord {
                        name: name.to_owned(),
                        description: description.clone(),
                        is_read_only: false,
                        roles: Vec::new(),
                        users: Vec::new(),
                    });
                    let sub_id = sub.id.clone();
                    let sub_guid = sub.guid();
                    topology.record_audit(
                        actor,
                        "btp.create.role-collection",
                        name,
                        "SUCCESS",
                        format!("Created security role collection '{name}' in subaccount '{sub_id}'"),
                    );
                    if want_json {
                        let doc = json!({
                            "subaccountGUID": sub_guid,
                            "subaccountId": sub_id,
                            "name": name,
                            "description": description,
                            "isReadOnly": false,
                            "roleReferences": [],
                            "users": []
                        });
                        return (0, json_lines(&doc), true);
                    }
                    (
                        0,
                        vec![format!(
                            "Created role collection '{name}' in subaccount '{sub_id}' on SAP Business AI Platform."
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
        "delete" => {
            let resource = args.get(1).map(String::as_str).unwrap_or("");
            match resource {
                "accounts/directory" => {
                    let target =
                        flag_value(&args[2..], &["--directory", "--id", "-d"]).or_else(|| {
                            positional_args(&args[2..], &["--directory", "--id", "-d"])
                                .first()
                                .copied()
                        });
                    let Some(target) = target else {
                        return (
                            1,
                            vec![
                                "Usage: btp delete accounts/directory <id-or-guid> [--confirm]"
                                    .to_owned(),
                            ],
                            false,
                        );
                    };
                    let idx = topology
                        .directories
                        .iter()
                        .position(|d| d.id == target || d.name == target || d.guid() == target);
                    let Some(pos) = idx else {
                        return (1, vec![format!("Directory '{target}' not found.")], false);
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
                    let mut doc = directory_to_cis_json(&removed, &ga_guid, &actor);
                    if let Some(obj) = doc.as_object_mut() {
                        obj.insert(
                            "entityState".to_owned(),
                            Value::String("DELETED".to_owned()),
                        );
                        obj.insert("state".to_owned(), Value::String("DELETED".to_owned()));
                    }
                    topology.record_audit(
                        actor,
                        "btp.delete.directory",
                        removed_guid.clone(),
                        "SUCCESS",
                        format!("Deleted directory '{}'", removed.name),
                    );
                    if want_json {
                        return (0, json_lines(&doc), true);
                    }
                    (
                        0,
                        vec![format!(
                            "Directory '{}' ({removed_guid}) deleted",
                            removed.name
                        )],
                        false,
                    )
                }
                "accounts/subaccount" => {
                    let target =
                        flag_value(&args[2..], &["--subaccount", "--id", "-sa"]).or_else(|| {
                            positional_args(&args[2..], &["--subaccount", "--id", "-sa"])
                                .first()
                                .copied()
                        });
                    let Some(target) = target else {
                        return (
                            1,
                            vec![
                                "Usage: btp delete accounts/subaccount <id-or-guid> [--confirm]"
                                    .to_owned(),
                            ],
                            false,
                        );
                    };
                    let idx = topology.subaccounts.iter().position(|s| {
                        s.id == target
                            || s.name == target
                            || s.subdomain == target
                            || s.guid() == target
                    });
                    let Some(pos) = idx else {
                        return (1, vec![format!("Subaccount '{target}' not found.")], false);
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
                    let mut doc = subaccount_to_cis_json(&removed, &ga_guid, &actor);
                    if let Some(obj) = doc.as_object_mut() {
                        obj.insert("state".to_owned(), Value::String("DELETED".to_owned()));
                    }
                    topology.record_audit(
                        actor,
                        "btp.delete.subaccount",
                        removed_guid.clone(),
                        "SUCCESS",
                        format!("Deleted subaccount '{}'", removed.display_name),
                    );
                    if want_json {
                        return (0, json_lines(&doc), true);
                    }
                    (
                        0,
                        vec![format!(
                            "Subaccount '{}' ({removed_guid}) deleted",
                            removed.display_name
                        )],
                        false,
                    )
                }
                other => (
                    1,
                    vec![format!(
                        "Unsupported 'btp delete' target '{other}'. Supported: accounts/directory, accounts/subaccount."
                    )],
                    false,
                ),
            }
        }
        "assign" => {
            let resource = args.get(1).map(String::as_str).unwrap_or("");
            match resource {
                "accounts/entitlement" => {
                    let target_sa =
                        flag_value(&args[2..], &["--to-subaccount", "--subaccount", "-sa"])
                            .unwrap_or(&topology.target.subaccount_id)
                            .to_owned();
                    let Some(service) = flag_value(&args[2..], &["--for-service", "--service"])
                    else {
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

                    let Some(sub) = resolve_subaccount_mut(topology, &target_sa) else {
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
                    let resolved_id = sub.id.clone();

                    topology.record_audit(
                        actor,
                        "btp.assign.entitlement",
                        resolved_id.clone(),
                        "SUCCESS",
                        format!("Assigned {amount} unit(s) of {display} ({plan}) to {resolved_id}"),
                    );
                    if want_json {
                        let doc = json!({
                            "globalAccountGUID": ga_guid,
                            "subaccountGUID": sub_guid,
                            "subaccountId": resolved_id,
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
                            "Assigned {amount} unit(s) of {display} (offering: {service}, plan: {plan}) to subaccount '{resolved_id}'."
                        )],
                        false,
                    )
                }
                "security/role-collection" | "security/role-collections" => {
                    let target_sa = flag_value(&args[2..], &["--subaccount", "-sa"])
                        .unwrap_or(&topology.target.subaccount_id)
                        .to_owned();
                    let pos = positional_args(
                        &args[2..],
                        &[
                            "--to-user",
                            "--user",
                            "--of-idp",
                            "--idp",
                            "--subaccount",
                            "-sa",
                            "--role",
                            "--role-collection",
                            "--name",
                        ],
                    );
                    let rc_name = flag_value(&args[2..], &["--role-collection", "--name"])
                        .or_else(|| pos.first().copied());
                    let user_email = flag_value(&args[2..], &["--to-user", "--user"]);
                    let role_to_add = flag_value(&args[2..], &["--role"]);
                    let idp = flag_value(&args[2..], &["--of-idp", "--idp"]).unwrap_or("sap.default");

                    let Some(rc_name) = rc_name else {
                        return (
                            1,
                            vec![
                                "Usage: btp assign security/role-collection <name> --to-user <email> [--of-idp <idp>] [--role <role>]"
                                    .to_owned(),
                            ],
                            false,
                        );
                    };
                    if user_email.is_none() && role_to_add.is_none() {
                        return (
                            1,
                            vec![
                                "Missing '--to-user <email>' or '--role <role>' for 'btp assign security/role-collection'."
                                    .to_owned(),
                            ],
                            false,
                        );
                    }
                    let Some(sub) = resolve_subaccount_mut(topology, &target_sa) else {
                        return (
                            1,
                            vec![format!("Subaccount '{target_sa}' not found.")],
                            false,
                        );
                    };
                    let sub_id = sub.id.clone();
                    let sub_guid = sub.guid();
                    let Some(rc) = sub
                        .role_collections
                        .iter_mut()
                        .find(|r| r.name.eq_ignore_ascii_case(rc_name))
                    else {
                        return (
                            1,
                            vec![format!(
                                "Role collection '{rc_name}' not found in subaccount '{sub_id}'. Run 'btp create security/role-collection {rc_name}' first."
                            )],
                            false,
                        );
                    };
                    let canonical_rc = rc.name.clone();
                    let mut messages = Vec::new();
                    if let Some(role) = role_to_add {
                        if !rc.roles.iter().any(|r| r.eq_ignore_ascii_case(role)) {
                            rc.roles.push(role.to_owned());
                        }
                        messages.push(format!(
                            "Assigned role '{role}' to role collection '{canonical_rc}' in subaccount '{sub_id}'."
                        ));
                    }
                    if let Some(email) = user_email {
                        if !rc.users.iter().any(|u| u.eq_ignore_ascii_case(email)) {
                            rc.users.push(email.to_owned());
                        }
                        messages.push(format!(
                            "Assigned role collection '{canonical_rc}' to user '{email}' (IdP: {idp}) in subaccount '{sub_id}'."
                        ));
                    }
                    let roles_snap = rc.roles.clone();
                    let users_snap = rc.users.clone();
                    topology.record_audit(
                        actor,
                        "btp.assign.role-collection",
                        canonical_rc.clone(),
                        "SUCCESS",
                        messages.join(" "),
                    );
                    if want_json {
                        let doc = json!({
                            "subaccountGUID": sub_guid,
                            "subaccountId": sub_id,
                            "roleCollection": canonical_rc,
                            "idp": idp,
                            "roles": roles_snap,
                            "users": users_snap
                        });
                        return (0, json_lines(&doc), true);
                    }
                    (0, messages, false)
                }
                "security/role" | "security/roles" => {
                    exec_btp_add_role(&args[2..], topology, &actor, want_json)
                }
                other => (
                    1,
                    vec![format!(
                        "Unsupported 'btp assign' target '{other}'. Supported: accounts/entitlement, security/role-collection, security/role."
                    )],
                    false,
                ),
            }
        }
        "add" => {
            let resource = args.get(1).map(String::as_str).unwrap_or("");
            match resource {
                "security/role" | "security/roles" => {
                    exec_btp_add_role(&args[2..], topology, &actor, want_json)
                }
                other => (
                    1,
                    vec![format!(
                        "Unsupported 'btp add' target '{other}'. Try 'btp add security/role <role> --to-role-collection <name>'."
                    )],
                    false,
                ),
            }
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

fn exec_btp_add_role(
    args: &[String],
    topology: &mut PlatformTopology,
    actor: &str,
    want_json: bool,
) -> (i32, Vec<String>, bool) {
    let target_sa = flag_value(args, &["--subaccount", "-sa"])
        .unwrap_or(&topology.target.subaccount_id)
        .to_owned();
    let pos = positional_args(
        args,
        &[
            "--to-role-collection",
            "--role-collection",
            "--role",
            "--role-template",
            "--app-id",
            "--subaccount",
            "-sa",
        ],
    );
    let role_name = flag_value(args, &["--role"]).or_else(|| pos.first().copied());
    let rc_name = flag_value(args, &["--to-role-collection", "--role-collection"])
        .or_else(|| pos.get(1).copied());
    let (Some(role_name), Some(rc_name)) = (role_name, rc_name) else {
        return (
            1,
            vec![
                "Usage: btp add security/role <role> --to-role-collection <name> [--subaccount <id>]"
                    .to_owned(),
            ],
            false,
        );
    };
    let Some(sub) = resolve_subaccount_mut(topology, &target_sa) else {
        return (
            1,
            vec![format!("Subaccount '{target_sa}' not found.")],
            false,
        );
    };
    let sub_id = sub.id.clone();
    let sub_guid = sub.guid();
    let Some(rc) = sub
        .role_collections
        .iter_mut()
        .find(|r| r.name.eq_ignore_ascii_case(rc_name))
    else {
        return (
            1,
            vec![format!(
                "Role collection '{rc_name}' not found in subaccount '{sub_id}'. Run 'btp create security/role-collection {rc_name}' first."
            )],
            false,
        );
    };
    let canonical_rc = rc.name.clone();
    if !rc.roles.iter().any(|r| r.eq_ignore_ascii_case(role_name)) {
        rc.roles.push(role_name.to_owned());
    }
    let roles_snap = rc.roles.clone();
    topology.record_audit(
        actor,
        "btp.add.role",
        format!("{canonical_rc}/{role_name}"),
        "SUCCESS",
        format!("Added role '{role_name}' to role collection '{canonical_rc}'"),
    );
    if want_json {
        let doc = json!({
            "subaccountGUID": sub_guid,
            "subaccountId": sub_id,
            "roleCollection": canonical_rc,
            "addedRole": role_name,
            "roles": roles_snap
        });
        return (0, json_lines(&doc), true);
    }
    (
        0,
        vec![format!(
            "Assigned role '{role_name}' to role collection '{canonical_rc}' in subaccount '{sub_id}'."
        )],
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn exec_cf(
    full_cmd: &str,
    line_no: usize,
    args: &[String],
    files: &[WorkspaceFile],
    topology: &mut PlatformTopology,
    mta_doc: Option<&MtaDocument>,
    console: &mut ConsoleBuffer,
    diagnostics: &mut Vec<PlaygroundDiagnostic>,
) -> (CliCommandResult, bool) {
    if matches!(args.first().map(String::as_str), Some("service-key" | "sk")) {
        let pos = positional_args(&args[1..], &[]);
        if pos.len() < 2 {
            return (
                err_res(
                    full_cmd,
                    "Usage: cf service-key <service-instance> <key-name>".to_owned(),
                ),
                false,
            );
        }
        let (instance, key_name) = (pos[0], pos[1]);
        let found = topology.active_space().and_then(|sp| {
            sp.service_keys
                .iter()
                .find(|k| k.service_instance == instance && k.key_name == key_name)
                .map(|k| k.credentials.clone())
        });
        let Some(creds) = found else {
            return (
                err_res(
                    full_cmd,
                    format!(
                        "Service key '{key_name}' for service instance '{instance}' not found. Run 'cf create-service-key {instance} {key_name}' first."
                    ),
                ),
                false,
            );
        };
        return (ok_res(full_cmd, json_lines(&creds)), true);
    }

    let res = exec_cf_inner(
        full_cmd,
        line_no,
        args,
        files,
        topology,
        mta_doc,
        console,
        diagnostics,
    );
    (res, false)
}

fn parse_cf_config_param(raw: &str, files: &[WorkspaceFile]) -> Result<Value, String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return serde_json::from_str(trimmed)
            .map_err(|e| format!("Invalid JSON passed to '-c': {e}"));
    }
    if let Some(ws) = find_ws_file(files, trimmed) {
        return serde_json::from_str(&ws.content)
            .map_err(|e| format!("Invalid JSON in file '{}': {e}", ws.name));
    }
    serde_json::from_str(trimmed)
        .map_err(|_| format!("Invalid '-c' parameter '{trimmed}': expected inline JSON object or existing workspace JSON file."))
}

fn merge_json_values(target: &mut Value, patch: &Value) {
    match (target, patch) {
        (Value::Object(t_map), Value::Object(p_map)) => {
            for (k, v) in p_map {
                if let Some(existing) = t_map.get_mut(k) {
                    merge_json_values(existing, v);
                } else {
                    t_map.insert(k.clone(), v.clone());
                }
            }
        }
        (t, p) => {
            *t = p.clone();
        }
    }
}

fn apply_service_instance_config(
    inst: &mut CfServiceInstance,
    params: &Value,
    default_org: &str,
    default_space: &str,
) {
    merge_json_values(&mut inst.parameters, params);

    // 1. Handle data.allowAllIPs / allowAllIPs -> ensure data.whitelistIPs reflects 0.0.0.0/0
    let allow_all = params
        .pointer("/data/allowAllIPs")
        .or_else(|| params.get("allowAllIPs"))
        .and_then(Value::as_bool);
    if allow_all == Some(true)
        && let Some(obj) = inst.parameters.as_object_mut()
    {
        let data = obj
            .entry("data".to_owned())
            .or_insert_with(|| json!({}));
        if let Some(d_obj) = data.as_object_mut() {
            d_obj
                .entry("whitelistIPs".to_owned())
                .or_insert_with(|| json!(["0.0.0.0/0"]));
        }
    }

    // 2. Handle data.serviceStopped / serviceStopped -> update status to stopped / running
    let stopped = params
        .pointer("/data/serviceStopped")
        .or_else(|| params.get("serviceStopped"))
        .and_then(Value::as_bool);
    if let Some(is_stopped) = stopped {
        inst.status = if is_stopped {
            "stopped".to_owned()
        } else {
            "running".to_owned()
        };
    }

    // 3. Handle instanceMapping / mappedOrg / mappedSpace (top-level or under data)
    let mapping_val = params
        .get("instanceMapping")
        .or_else(|| params.pointer("/data/instanceMapping"));
    if let Some(mv) = mapping_val {
        match mv {
            Value::Bool(true) => {
                inst.mapped_org = Some(default_org.to_owned());
                inst.mapped_space = Some(default_space.to_owned());
            }
            Value::Bool(false) => {
                inst.mapped_org = None;
                inst.mapped_space = None;
            }
            Value::String(s) => {
                let s_trim = s.trim();
                if let Some((o, sp)) = s_trim.split_once('/') {
                    inst.mapped_org = Some(o.trim().to_owned());
                    inst.mapped_space = Some(sp.trim().to_owned());
                } else if !s_trim.is_empty() {
                    inst.mapped_org = Some(s_trim.to_owned());
                    inst.mapped_space = Some(default_space.to_owned());
                }
            }
            Value::Object(map) => {
                let org = map
                    .get("org")
                    .or_else(|| map.get("organization"))
                    .or_else(|| map.get("orgName"))
                    .and_then(Value::as_str)
                    .unwrap_or(default_org);
                let space = map
                    .get("space")
                    .or_else(|| map.get("spaceName"))
                    .and_then(Value::as_str)
                    .unwrap_or(default_space);
                inst.mapped_org = Some(org.to_owned());
                inst.mapped_space = Some(space.to_owned());
            }
            _ => {}
        }
    }

    if let Some(org) = params
        .get("mappedOrg")
        .or_else(|| params.pointer("/data/mappedOrg"))
        .and_then(Value::as_str)
    {
        inst.mapped_org = Some(org.to_owned());
        if inst.mapped_space.is_none() {
            inst.mapped_space = Some(default_space.to_owned());
        }
    }
    if let Some(sp) = params
        .get("mappedSpace")
        .or_else(|| params.pointer("/data/mappedSpace"))
        .and_then(Value::as_str)
    {
        inst.mapped_space = Some(sp.to_owned());
        if inst.mapped_org.is_none() {
            inst.mapped_org = Some(default_org.to_owned());
        }
    }
}

fn format_ip_allowlist(params: &Value) -> Option<String> {
    let allow_all = params
        .pointer("/data/allowAllIPs")
        .or_else(|| params.get("allowAllIPs"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ips = params
        .pointer("/data/whitelistIPs")
        .or_else(|| params.get("whitelistIPs"));
    match ips {
        Some(Value::Array(arr)) => {
            let list: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
            if list.is_empty() && allow_all {
                Some("0.0.0.0/0 (allowAllIPs)".to_owned())
            } else if !list.is_empty() {
                if allow_all || list.contains(&"0.0.0.0/0") {
                    Some(format!("{} (all IPs allowed)", list.join(", ")))
                } else {
                    Some(list.join(", "))
                }
            } else {
                None
            }
        }
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        _ if allow_all => Some("0.0.0.0/0 (all IPs allowed)".to_owned()),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn exec_cf_inner(
    full_cmd: &str,
    line_no: usize,
    args: &[String],
    files: &[WorkspaceFile],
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
                "  cf apps | cf services | cf service <instance> | cf routes".to_owned(),
                "  cf create-service <service> <plan> <instance> [-c <json|file.json>]".to_owned(),
                "  cf update-service <instance> [-c <json|file.json>]".to_owned(),
                "  cf delete-service <instance> [-f]".to_owned(),
                "  cf create-service-key <instance> <key-name> | cf service-key <instance> <key-name>".to_owned(),
                "  cf service-keys <instance> | cf delete-service-key <instance> <key-name>".to_owned(),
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
                        service_keys: Vec::new(),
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
        "service" => {
            let pos = positional_args(&args[1..], &[]);
            let Some(&instance) = pos.first() else {
                return err_res(full_cmd, "Usage: cf service <service-instance>".to_owned());
            };
            let guid_only = args[1..].iter().any(|a| a == "--guid");
            let Some(svc) = topology
                .active_space()
                .and_then(|sp| sp.service_instances.iter().find(|s| s.name == instance))
            else {
                return err_res(
                    full_cmd,
                    format!(
                        "Service instance '{instance}' not found in space '{}'.",
                        topology.target.cf_space
                    ),
                );
            };
            let guid = deterministic_uuid(&format!("cf-service:{}:{}", svc.service, svc.name));
            if guid_only {
                return ok_res(full_cmd, vec![guid]);
            }
            let status_display = match svc.status.as_str() {
                "stopped" => "stopped".to_owned(),
                "running" => "running".to_owned(),
                other => format!("running ({other})"),
            };
            let bound_str = if svc.bound_apps.is_empty() {
                "(none)".to_owned()
            } else {
                svc.bound_apps.join(", ")
            };
            let mapping_str = match (&svc.mapped_org, &svc.mapped_space) {
                (Some(o), Some(s)) => format!("{o} / {s}"),
                (Some(o), None) => o.clone(),
                _ => "(not mapped)".to_owned(),
            };
            let params_str =
                serde_json::to_string_pretty(&svc.parameters).unwrap_or_else(|_| "{}".to_owned());
            let mut lines = vec![
                format!(
                    "Showing info of service '{}' in org {} / space {} as {}...",
                    svc.name, topology.target.cf_org, topology.target.cf_space, actor
                ),
                format!("name:             {}", svc.name),
                format!("guid:             {guid}"),
                "type:             managed".to_owned(),
                format!("offering:         {} ({})", svc.service, svc.display_name),
                format!("plan:             {}", svc.plan),
                format!("status:           {status_display}"),
                format!("bound apps:       {bound_str}"),
                format!("mapped org/space: {mapping_str}"),
            ];
            if let Some(ip_list) = format_ip_allowlist(&svc.parameters) {
                lines.push(format!("ip allowlist:     {ip_list}"));
            }
            lines.push(format!("parameters:       {params_str}"));
            ok_res(full_cmd, lines)
        }
        "create-service" | "cs" => {
            let pos = positional_args(&args[1..], &["-c", "-t"]);
            if pos.len() < 3 {
                return err_res(
                    full_cmd,
                    "Usage: cf create-service <service> <plan> <instance> [-c <json|file.json>]"
                        .to_owned(),
                );
            }
            let (service, plan, instance) = (pos[0], pos[1], pos[2]);
            let params: Value = match flag_value(&args[1..], &["-c"]) {
                Some(raw) => match parse_cf_config_param(raw, files) {
                    Ok(v) => v,
                    Err(err) => return err_res(full_cmd, err),
                },
                None => json!({}),
            };
            let display = service_display_name(service);
            let default_org = topology.target.cf_org.clone();
            let default_space = topology.target.cf_space.clone();

            let mut inst = CfServiceInstance {
                name: instance.to_owned(),
                service: service.to_owned(),
                display_name: display.clone(),
                plan: plan.to_owned(),
                status: "create succeeded".to_owned(),
                bound_apps: Vec::new(),
                parameters: json!({}),
                tags: vec![service.to_owned()],
                mapped_org: None,
                mapped_space: None,
            };
            if params != json!({}) {
                apply_service_instance_config(&mut inst, &params, &default_org, &default_space);
            }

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
                space.service_instances.push(inst);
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
        "update-service" => {
            let pos = positional_args(&args[1..], &["-c", "-p", "-t"]);
            let Some(&instance) = pos.first() else {
                return err_res(
                    full_cmd,
                    "Usage: cf update-service <instance> [-c '<json>' | -c <file.json>]".to_owned(),
                );
            };
            let new_plan = flag_value(&args[1..], &["-p"]).map(str::to_owned);
            let params: Value = match flag_value(&args[1..], &["-c"]) {
                Some(raw) => match parse_cf_config_param(raw, files) {
                    Ok(v) => v,
                    Err(err) => return err_res(full_cmd, err),
                },
                None => json!({}),
            };
            let default_org = topology.target.cf_org.clone();
            let default_space = topology.target.cf_space.clone();

            let updated_summary = if let Some(space) = topology.active_space_mut() {
                let Some(inst) = space
                    .service_instances
                    .iter_mut()
                    .find(|s| s.name == instance)
                else {
                    return err_res(
                        full_cmd,
                        format!(
                            "Service instance '{instance}' not found in space '{}'.",
                            space.name
                        ),
                    );
                };
                if let Some(ref p) = new_plan {
                    inst.plan = p.clone();
                }
                apply_service_instance_config(inst, &params, &default_org, &default_space);
                if inst.status == "create succeeded" {
                    inst.status = "running".to_owned();
                }
                (
                    inst.display_name.clone(),
                    inst.plan.clone(),
                    inst.status.clone(),
                    format_ip_allowlist(&inst.parameters),
                    inst.mapped_org.clone(),
                    inst.mapped_space.clone(),
                )
            } else {
                return err_res(full_cmd, "No active Cloud Foundry space.".to_owned());
            };

            let (display, plan, status, ip_allowlist, mapped_org, mapped_space) = updated_summary;
            topology.record_audit(
                actor,
                "cf.update-service",
                instance,
                "SUCCESS",
                format!("Updated {display} '{instance}' (plan: {plan}, status: {status})"),
            );
            let mut lines = vec![
                format!(
                    "Updating service instance '{instance}' ({display}, plan '{plan}') in org {default_org} / space {default_space} ... OK"
                ),
                format!("  Status:           {status}"),
            ];
            if let Some(ips) = ip_allowlist {
                lines.push(format!("  IP Allowlist:     {ips}"));
            }
            if let (Some(o), Some(sp)) = (mapped_org, mapped_space) {
                lines.push(format!("  Instance Mapping: org={o}, space={sp}"));
            }
            ok_res(full_cmd, lines)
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
                space
                    .service_keys
                    .retain(|k| k.service_instance != instance);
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
        "create-service-key" | "csk" => {
            let pos = positional_args(&args[1..], &["-c"]);
            if pos.len() < 2 {
                return err_res(
                    full_cmd,
                    "Usage: cf create-service-key <service-instance> <key-name> [-c <json>]"
                        .to_owned(),
                );
            }
            let (instance, key_name) = (pos[0], pos[1]);
            // Auto-provision sandbox CIS instance when referencing a not-yet-created instance
            if let Some(space) = topology.active_space_mut()
                && !space.service_instances.iter().any(|s| s.name == instance)
            {
                let offering = "cis";
                space.service_instances.push(CfServiceInstance {
                    name: instance.to_owned(),
                    service: offering.to_owned(),
                    display_name: service_display_name(offering),
                    plan: "local".to_owned(),
                    status: "create succeeded".to_owned(),
                    bound_apps: Vec::new(),
                    parameters: json!({}),
                    tags: vec![offering.to_owned()],
                    mapped_org: None,
                    mapped_space: None,
                });
            }
            let creds = topology.generate_service_key_credentials(instance);
            if let Some(space) = topology.active_space_mut() {
                if let Some(existing) = space
                    .service_keys
                    .iter_mut()
                    .find(|k| k.service_instance == instance && k.key_name == key_name)
                {
                    existing.credentials = creds;
                } else {
                    space.service_keys.push(CfServiceKey {
                        service_instance: instance.to_owned(),
                        key_name: key_name.to_owned(),
                        credentials: creds,
                    });
                }
            }
            topology.record_audit(
                actor,
                "cf.create-service-key",
                format!("{instance}/{key_name}"),
                "SUCCESS",
                format!("Created service key '{key_name}' for '{instance}'"),
            );
            ok_res(
                full_cmd,
                vec![format!(
                    "Creating service key '{key_name}' for service instance '{instance}' ... OK"
                )],
            )
        }
        "service-keys" | "sks" => {
            let pos = positional_args(&args[1..], &[]);
            let Some(&instance) = pos.first() else {
                return err_res(
                    full_cmd,
                    "Usage: cf service-keys <service-instance>".to_owned(),
                );
            };
            let keys: Vec<String> = topology
                .active_space()
                .map(|sp| {
                    sp.service_keys
                        .iter()
                        .filter(|k| k.service_instance == instance)
                        .map(|k| k.key_name.clone())
                        .collect()
                })
                .unwrap_or_default();
            let mut lines = vec![
                format!("Getting keys for service instance '{instance}'..."),
                "NAME".to_owned(),
            ];
            if keys.is_empty() {
                lines.push("(no service keys)".to_owned());
            } else {
                lines.extend(keys);
            }
            ok_res(full_cmd, lines)
        }
        "delete-service-key" | "dsk" => {
            let pos = positional_args(&args[1..], &[]);
            if pos.len() < 2 {
                return err_res(
                    full_cmd,
                    "Usage: cf delete-service-key <service-instance> <key-name> [-f]".to_owned(),
                );
            }
            let (instance, key_name) = (pos[0], pos[1]);
            let removed = if let Some(space) = topology.active_space_mut() {
                let before = space.service_keys.len();
                space
                    .service_keys
                    .retain(|k| !(k.service_instance == instance && k.key_name == key_name));
                space.service_keys.len() < before
            } else {
                false
            };
            if !removed {
                return err_res(
                    full_cmd,
                    format!(
                        "Service key '{key_name}' for service instance '{instance}' not found."
                    ),
                );
            }
            topology.record_audit(
                actor,
                "cf.delete-service-key",
                format!("{instance}/{key_name}"),
                "SUCCESS",
                format!("Deleted service key '{key_name}' for '{instance}'"),
            );
            ok_res(
                full_cmd,
                vec![format!(
                    "Deleting key '{key_name}' for service instance '{instance}' ... OK"
                )],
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

// ---------------------------------------------------------------------------
// Simulated Developer Workflow CLIs: `cds`, `npm`, `git`
// ---------------------------------------------------------------------------

fn upsert_vfs_if_absent(files: &mut Vec<WorkspaceFile>, path: &str, content: &str) {
    if find_ws_file(files, path).is_some() {
        return;
    }
    let lines: Vec<String> = content.lines().map(str::to_owned).collect();
    let _ = write_vfs_file(files, path, &lines, RedirectMode::Truncate);
}

fn collect_cds_add_features(args: &[String]) -> Vec<String> {
    let mut features = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--add" {
            if let Some(val) = args.get(i + 1) {
                for item in val.split(',') {
                    let t = item.trim().to_ascii_lowercase();
                    if !t.is_empty() && !features.contains(&t) {
                        features.push(t);
                    }
                }
                i += 2;
                continue;
            }
        } else if let Some(val) = a.strip_prefix("--add=") {
            for item in val.split(',') {
                let t = item.trim().to_ascii_lowercase();
                if !t.is_empty() && !features.contains(&t) {
                    features.push(t);
                }
            }
        }
        i += 1;
    }
    features
}

fn discover_cds_build_artifacts(files: &[WorkspaceFile]) -> (Vec<String>, Vec<String>) {
    let mut tables = Vec::new();
    let mut views = Vec::new();

    for f in files {
        if !f.name.to_ascii_lowercase().ends_with(".cds") {
            continue;
        }
        let mut namespace = String::new();
        let mut current_service: Option<String> = None;
        let mut prev_exists_ann = false;

        for raw_line in f.content.lines() {
            let line = raw_line.split("//").next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if line.contains("@cds.persistence.exists") || line.contains("@cds.persistence.calcview")
            {
                prev_exists_ann = true;
                continue;
            }
            if let Some(rest) = line.strip_prefix("namespace ") {
                namespace = rest.trim_end_matches(';').trim().to_owned();
                continue;
            }
            if let Some(rest) = line.strip_prefix("service ") {
                let svc_name = rest
                    .split(|c: char| c.is_whitespace() || c == '{' || c == '@')
                    .next()
                    .unwrap_or("CatalogService")
                    .trim();
                if !svc_name.is_empty() {
                    current_service = Some(svc_name.replace('.', "_").to_ascii_uppercase());
                }
                continue;
            }
            if let Some(rest) = line.strip_prefix("entity ") {
                let ent_name = rest
                    .split(|c: char| c.is_whitespace() || c == '{' || c == ':' || c == ';')
                    .next()
                    .unwrap_or("")
                    .trim();
                if ent_name.is_empty() {
                    prev_exists_ann = false;
                    continue;
                }
                if prev_exists_ann {
                    prev_exists_ann = false;
                    continue;
                }
                let is_proj = rest.contains(" as projection on ") || rest.contains(" as select from ");
                if is_proj || current_service.is_some() {
                    let prefix = current_service
                        .as_deref()
                        .unwrap_or("CATALOGSERVICE");
                    let vname = format!("{prefix}_{}.hdbview", ent_name.to_ascii_uppercase());
                    if !views.contains(&vname) {
                        views.push(vname);
                    }
                } else {
                    let tname = if namespace.is_empty() {
                        format!("{}.hdbtable", ent_name.replace('.', "_").to_ascii_uppercase())
                    } else {
                        format!(
                            "{}_{}.hdbtable",
                            namespace.replace('.', "_").to_ascii_uppercase(),
                            ent_name.replace('.', "_").to_ascii_uppercase()
                        )
                    };
                    if !tables.contains(&tname) {
                        tables.push(tname);
                    }
                }
            } else if !line.starts_with('@') {
                prev_exists_ann = false;
            }
        }
    }

    if tables.is_empty() && views.is_empty() {
        tables = vec![
            "APP_INTERACTIONS_HEADERS.hdbtable".to_owned(),
            "APP_INTERACTIONS_ITEMS.hdbtable".to_owned(),
        ];
        views = vec![
            "CATALOGSERVICE_INTERACTIONS_HEADER.hdbview".to_owned(),
            "CATALOGSERVICE_INTERACTIONS_ITEMS.hdbview".to_owned(),
            "CATALOGSERVICE_LANGUAGES.hdbview".to_owned(),
        ];
    }

    (tables, views)
}

fn is_builtin_cap_role(role: &str) -> bool {
    matches!(
        role.trim().to_ascii_lowercase().as_str(),
        "authenticated-user"
            | "any"
            | "system-user"
            | "internal-user"
            | "identified-user"
            | ""
    )
}

fn extract_quoted_strings(fragment: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = fragment.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\'' || chars[i] == '"' {
            let quote = chars[i];
            i += 1;
            let mut val = String::new();
            while i < chars.len() && chars[i] != quote {
                val.push(chars[i]);
                i += 1;
            }
            if !val.trim().is_empty() {
                out.push(val.trim().to_owned());
            }
        }
        i += 1;
    }
    out
}

fn extract_custom_cds_roles(files: &[WorkspaceFile], path_filter: Option<&str>) -> Vec<String> {
    let mut roles: Vec<String> = Vec::new();
    let norm_filter = path_filter
        .map(|p| {
            p.trim()
                .trim_start_matches("./")
                .trim_matches('/')
                .to_ascii_lowercase()
        })
        .filter(|s| !s.is_empty() && s != ".");

    let matching_files: Vec<&WorkspaceFile> = files
        .iter()
        .filter(|f| {
            let lower = f.name.to_ascii_lowercase();
            if !lower.ends_with(".cds") {
                return false;
            }
            match &norm_filter {
                Some(prefix) => {
                    lower == *prefix
                        || lower.starts_with(&format!("{prefix}/"))
                        || lower.contains(prefix)
                }
                None => true,
            }
        })
        .collect();

    let scan_files: Vec<&WorkspaceFile> = if matching_files.is_empty() {
        files
            .iter()
            .filter(|f| f.name.to_ascii_lowercase().ends_with(".cds"))
            .collect()
    } else {
        matching_files
    };

    for f in scan_files {
        let content = &f.content;
        // 1. Scan `@requires` / `requires:` annotations
        for marker in ["@requires", "requires:"] {
            let mut cursor = 0usize;
            while let Some(rel) = content[cursor..].find(marker) {
                let start = cursor + rel + marker.len();
                let rest = &content[start..];
                let end = rest
                    .find(['\n', ';', ')'])
                    .map(|p| p + 1)
                    .unwrap_or(rest.len())
                    .min(200);
                let snippet = &rest[..end];
                for r in extract_quoted_strings(snippet) {
                    if !is_builtin_cap_role(&r) && !roles.contains(&r) {
                        roles.push(r);
                    }
                }
                cursor = start;
            }
        }
        // 2. Scan `@restrict` `to:` role clauses
        let mut cursor = 0usize;
        while let Some(rel) = content[cursor..].find("to:") {
            let start = cursor + rel + 3;
            let rest = &content[start..];
            let trimmed_start = rest.trim_start();
            let snippet = if let Some(after_br) = trimmed_start.strip_prefix('[') {
                let end = after_br.find(']').unwrap_or(after_br.len().min(160));
                &after_br[..end]
            } else {
                let end = trimmed_start
                    .find([',', '}', '\n', ']'])
                    .unwrap_or(trimmed_start.len().min(80));
                &trimmed_start[..end]
            };
            for r in extract_quoted_strings(snippet) {
                if !is_builtin_cap_role(&r) && !roles.contains(&r) {
                    roles.push(r);
                }
            }
            cursor = start;
        }
    }

    roles
}

fn infer_project_name(files: &[WorkspaceFile]) -> String {
    if let Some(pkg) = find_ws_file(files, "package.json")
        && let Ok(parsed) = serde_json::from_str::<Value>(&pkg.content)
        && let Some(name) = parsed.get("name").and_then(Value::as_str)
        && !name.trim().is_empty()
    {
        return name.trim().to_owned();
    }
    "MyHANAApp".to_owned()
}

fn discover_cds_watch_services(files: &[WorkspaceFile]) -> Vec<(String, String, Vec<String>)> {
    let mut services = Vec::new();
    for f in files {
        if !f.name.to_ascii_lowercase().ends_with(".cds") {
            continue;
        }
        let mut cur_name: Option<String> = None;
        let mut cur_path = String::new();
        let mut cur_entities: Vec<String> = Vec::new();
        let mut depth = 0i32;

        for raw_line in f.content.lines() {
            let line = raw_line.split("//").next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if cur_name.is_none()
                && let Some(rest) = line.strip_prefix("service ")
            {
                let svc_name = rest
                    .split(|c: char| c.is_whitespace() || c == '{' || c == '@')
                    .next()
                    .unwrap_or("CatalogService")
                    .trim()
                    .to_owned();
                let short = svc_name
                    .strip_suffix("Service")
                    .unwrap_or(&svc_name)
                    .to_ascii_lowercase();
                let explicit_path = if let Some(p_idx) = rest.find("path:") {
                    extract_quoted_strings(&rest[p_idx..]).into_iter().next()
                } else {
                    None
                };
                cur_path = explicit_path.unwrap_or_else(|| format!("/odata/v4/{short}"));
                cur_name = Some(svc_name);
                cur_entities.clear();
                depth = line.matches('{').count() as i32 - line.matches('}').count() as i32;
                continue;
            }
            if let Some(ref name) = cur_name {
                if let Some(rest) = line.strip_prefix("entity ") {
                    let ent = rest
                        .split(|c: char| c.is_whitespace() || c == '{' || c == ':')
                        .next()
                        .unwrap_or("")
                        .trim();
                    if !ent.is_empty() && !cur_entities.iter().any(|e| e == ent) {
                        cur_entities.push(ent.to_owned());
                    }
                }
                depth += line.matches('{').count() as i32 - line.matches('}').count() as i32;
                if depth <= 0 {
                    services.push((name.clone(), cur_path.clone(), cur_entities.clone()));
                    cur_name = None;
                }
            }
        }
        if let Some(name) = cur_name {
            services.push((name, cur_path, cur_entities));
        }
    }

    if services.is_empty() {
        services.push((
            "CatalogService".to_owned(),
            "/odata/v4/catalog".to_owned(),
            vec![
                "Interactions_Header".to_owned(),
                "Interactions_Items".to_owned(),
                "Languages".to_owned(),
                "V_Interaction".to_owned(),
            ],
        ));
    }

    services
}

fn exec_cds(_full_cmd: &str, args: &[String], ctx: &mut ShellCtx<'_>) -> LineExecOutcome {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" || args[0] == "help" {
        return LineExecOutcome {
            exit_code: 0,
            output: vec![
                "SAP Cloud Application Programming Model CLI (`cds`) — SAP Business AI Platform Sandbox"
                    .to_owned(),
                "Supported commands:".to_owned(),
                "  cds init <project> [--add hana,xsuaa,mta,approuter,samples]".to_owned(),
                "  cds add <hana|xsuaa|mta|approuter|samples>".to_owned(),
                "  cds build [--production]".to_owned(),
                "  cds compile <path> --to xsuaa|sql|csn".to_owned(),
                "  cds bind -2 <service>[:<key>] | cds bind --exec -- <cmd>".to_owned(),
                "  cds watch [--profile hybrid]".to_owned(),
                "  cds version | cds --version".to_owned(),
            ],
            is_json: false,
            is_success: false,
            cleared: false,
        };
    }

    match args[0].as_str() {
        "version" | "--version" | "-v" => LineExecOutcome {
            exit_code: 0,
            output: vec![
                "@sap/cds: 10.0.0".to_owned(),
                "@sap/cds-compiler: 6.0.0".to_owned(),
                "@sap/cds-dk: 10.0.0".to_owned(),
                "@sap/cds-dk (global): 10.0.0".to_owned(),
                "Node.js: 22.14.0 (WASM Sandbox)".to_owned(),
                format!("home: {}", ctx.cwd),
            ],
            is_json: false,
            is_success: false,
            cleared: false,
        },
        "init" => {
            let features = collect_cds_add_features(&args[1..]);
            let pos = positional_args(&args[1..], &["--add"]);
            let project = pos.first().copied().unwrap_or("MyHANAApp");
            let has_hana = features.is_empty() || features.iter().any(|f| f == "hana");
            let has_xsuaa = features.is_empty() || features.iter().any(|f| f == "xsuaa");
            let has_mta = features.is_empty() || features.iter().any(|f| f == "mta");
            let has_approuter = features.is_empty() || features.iter().any(|f| f == "approuter");

            let pkg_json = json!({
                "name": project,
                "version": "1.0.0",
                "dependencies": {
                    "@sap/cds": "^10",
                    "express": "^4"
                },
                "scripts": {
                    "start": "cds-serve"
                },
                "cds": {
                    "requires": {
                        "db": if has_hana { json!({ "kind": "hana-cloud" }) } else { json!({ "kind": "sqlite" }) },
                        "auth": if has_xsuaa { json!({ "kind": "xsuaa" }) } else { json!({ "kind": "mocked" }) }
                    }
                }
            });
            upsert_vfs_if_absent(
                ctx.files,
                "package.json",
                &serde_json::to_string_pretty(&pkg_json).unwrap_or_default(),
            );
            upsert_vfs_if_absent(
                ctx.files,
                "db/schema.cds",
                "namespace app.interactions;\nusing { Country, Currency } from '@sap/cds/common';\nentity Headers {\n  key ID : Integer;\n  partner : String(10);\n  country : Country;\n}\nentity Items {\n  key ID : Integer;\n  interaction : Association to Headers;\n  text : String(1024);\n  date : Timestamp;\n  price : Decimal(10, 2);\n  currency : Currency;\n}\n",
            );
            upsert_vfs_if_absent(
                ctx.files,
                "srv/cat-service.cds",
                "using app.interactions from '../db/schema';\nservice CatalogService @(path: '/odata/v4/catalog') {\n  entity Interactions_Header as projection on interactions.Headers;\n  entity Interactions_Items as projection on interactions.Items;\n}\n",
            );
            if has_xsuaa {
                let xs_sec = json!({
                    "xsappname": project,
                    "tenant-mode": "dedicated",
                    "scopes": [],
                    "attributes": [],
                    "role-templates": [],
                    "oauth2-configuration": {
                        "redirect-uris": ["https://*.cfapps.eu10.hana.ondemand.com/**"]
                    }
                });
                upsert_vfs_if_absent(
                    ctx.files,
                    "xs-security.json",
                    &serde_json::to_string_pretty(&xs_sec).unwrap_or_default(),
                );
            }
            if has_mta {
                let mta = format!(
                    "_schema-version: \"3.3.0\"\nID: {project}\nversion: 1.0.0\nmodules:\n  - name: {project}-srv\n    type: nodejs\n    path: gen/srv\n"
                );
                upsert_vfs_if_absent(ctx.files, "mta.yaml", &mta);
            }
            if has_approuter {
                let xs_app = json!({
                    "welcomeFile": "/index.html",
                    "authenticationMethod": "route",
                    "routes": [
                        {
                            "source": "^/user-api(.*)",
                            "target": "$1",
                            "service": "sap-approuter-userapi"
                        },
                        {
                            "source": "^/(.*)$",
                            "target": "$1",
                            "destination": "srv-api",
                            "csrfProtection": true
                        }
                    ]
                });
                upsert_vfs_if_absent(
                    ctx.files,
                    "app/router/xs-app.json",
                    &serde_json::to_string_pretty(&xs_app).unwrap_or_default(),
                );
            }

            let feat_note = if features.is_empty() {
                "default CAP full-stack facets".to_owned()
            } else {
                features.join(", ")
            };
            let mut lines = vec![
                format!("Creating new CAP project in ./{project} (features: {feat_note})..."),
                format!("  {project}/"),
                "  ├── db/".to_owned(),
                "  │   └── schema.cds".to_owned(),
                "  ├── srv/".to_owned(),
                "  │   └── cat-service.cds".to_owned(),
                "  ├── app/".to_owned(),
                "  │   └── router/".to_owned(),
                "  │       └── xs-app.json".to_owned(),
                "  ├── mta.yaml".to_owned(),
                "  ├── xs-security.json".to_owned(),
                "  └── package.json".to_owned(),
                format!("Successfully created CAP project '{project}' ... OK"),
            ];
            if !has_approuter {
                lines.retain(|l| !l.contains("router") && !l.contains("xs-app.json"));
            }
            if !has_mta {
                lines.retain(|l| !l.contains("mta.yaml"));
            }
            if !has_xsuaa {
                lines.retain(|l| !l.contains("xs-security.json"));
            }

            LineExecOutcome {
                exit_code: 0,
                output: lines,
                is_json: false,
                is_success: true,
                cleared: false,
            }
        }
        "add" => {
            let features: Vec<String> = args[1..]
                .iter()
                .filter(|a| !a.starts_with('-'))
                .flat_map(|a| a.split(','))
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            if features.is_empty() {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec!["Usage: cds add <hana|xsuaa|mta|approuter|samples>".to_owned()],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
            let project = infer_project_name(ctx.files);
            let mut lines = Vec::new();
            for feat in &features {
                match feat.as_str() {
                    "xsuaa" => {
                        let xs_sec = json!({
                            "xsappname": project,
                            "tenant-mode": "dedicated",
                            "scopes": [],
                            "role-templates": [],
                            "oauth2-configuration": {
                                "redirect-uris": ["https://*.cfapps.eu10.hana.ondemand.com/**"]
                            }
                        });
                        upsert_vfs_if_absent(
                            ctx.files,
                            "xs-security.json",
                            &serde_json::to_string_pretty(&xs_sec).unwrap_or_default(),
                        );
                    }
                    "mta" => {
                        let mta = format!(
                            "_schema-version: \"3.3.0\"\nID: {project}\nversion: 1.0.0\nmodules:\n  - name: {project}-srv\n    type: nodejs\n    path: gen/srv\n"
                        );
                        upsert_vfs_if_absent(ctx.files, "mta.yaml", &mta);
                    }
                    "approuter" => {
                        let xs_app = json!({
                            "welcomeFile": "/index.html",
                            "authenticationMethod": "route",
                            "routes": [{
                                "source": "^/(.*)$",
                                "target": "$1",
                                "destination": "srv-api"
                            }]
                        });
                        upsert_vfs_if_absent(
                            ctx.files,
                            "app/router/xs-app.json",
                            &serde_json::to_string_pretty(&xs_app).unwrap_or_default(),
                        );
                    }
                    _ => {}
                }
                lines.push(format!("Adding feature '{feat}' to CAP project '{project}' ... OK"));
            }
            LineExecOutcome {
                exit_code: 0,
                output: lines,
                is_json: false,
                is_success: true,
                cleared: false,
            }
        }
        "build" => {
            let is_prod = args[1..]
                .iter()
                .any(|a| a == "--production" || a == "--for" || a == "production");
            let (tables, views) = discover_cds_build_artifacts(ctx.files);
            let calcviews: Vec<String> = ctx
                .files
                .iter()
                .filter(|f| f.name.to_ascii_lowercase().ends_with(".hdbcalculationview"))
                .map(|f| f.name.clone())
                .collect();
            let mut lines = vec![format!(
                "[cds] - building project [{}] ({})",
                ctx.cwd,
                if is_prod { "production" } else { "development" }
            )];
            lines.push("  build task: nodejs -> gen/srv".to_owned());
            lines.push("    gen/srv/srv/csn.json".to_owned());
            lines.push("  build task: hana -> gen/db".to_owned());
            for t in &tables {
                lines.push(format!("    gen/db/src/gen/{t}"));
            }
            for v in &views {
                lines.push(format!("    gen/db/src/gen/{v}"));
            }
            for cv in &calcviews {
                lines.push(format!("    gen/db/src/{cv}"));
            }
            lines.push(format!(
                "[cds] - build completed in 42 ms ({} table(s), {} view(s)) ... OK",
                tables.len(),
                views.len()
            ));
            LineExecOutcome {
                exit_code: 0,
                output: lines,
                is_json: false,
                is_success: true,
                cleared: false,
            }
        }
        "compile" => {
            let target_fmt = flag_value(&args[1..], &["--to", "-2"])
                .unwrap_or("csn")
                .to_ascii_lowercase();
            let pos = positional_args(&args[1..], &["--to", "-2", "--service", "-s"]);
            let path_filter = pos.first().copied();

            if target_fmt == "xsuaa" {
                let xsappname = infer_project_name(ctx.files);
                let custom_roles = extract_custom_cds_roles(ctx.files, path_filter);
                let scopes: Vec<Value> = custom_roles
                    .iter()
                    .map(|r| {
                        json!({
                            "name": format!("$XSAPPNAME.{r}"),
                            "description": r
                        })
                    })
                    .collect();
                let role_templates: Vec<Value> = custom_roles
                    .iter()
                    .map(|r| {
                        json!({
                            "name": r,
                            "description": "generated",
                            "scope-references": [format!("$XSAPPNAME.{r}")],
                            "attribute-references": []
                        })
                    })
                    .collect();
                let doc = json!({
                    "xsappname": xsappname,
                    "tenant-mode": "dedicated",
                    "scopes": scopes,
                    "attributes": [],
                    "role-templates": role_templates,
                    "oauth2-configuration": {
                        "redirect-uris": ["https://*.cfapps.eu10.hana.ondemand.com/**"]
                    }
                });
                return LineExecOutcome {
                    exit_code: 0,
                    output: json_lines(&doc),
                    is_json: true,
                    is_success: false,
                    cleared: false,
                };
            }

            let (tables, views) = discover_cds_build_artifacts(ctx.files);
            if target_fmt == "sql" || target_fmt == "hana" || target_fmt == "hdbtable" {
                let mut lines = Vec::new();
                for t in &tables {
                    let clean = t.trim_end_matches(".hdbtable");
                    lines.push(format!("CREATE COLUMN TABLE {clean} (ID INTEGER PRIMARY KEY);"));
                }
                for v in &views {
                    let clean = v.trim_end_matches(".hdbview");
                    lines.push(format!("CREATE VIEW {clean} AS SELECT * FROM {};", tables.first().map(|s| s.trim_end_matches(".hdbtable")).unwrap_or("DUAL")));
                }
                return LineExecOutcome {
                    exit_code: 0,
                    output: lines,
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }

            let doc = json!({
                "csnInteropEffective": "1.0",
                "definitions": tables.iter().chain(views.iter()).map(|n| (n.clone(), json!({ "kind": "entity" }))).collect::<serde_json::Map<String, Value>>()
            });
            LineExecOutcome {
                exit_code: 0,
                output: json_lines(&doc),
                is_json: true,
                is_success: false,
                cleared: false,
            }
        }
        "bind" => {
            let is_exec = args[1..].iter().any(|a| a == "--exec");
            if is_exec {
                let exec_cmd = if let Some(sep_idx) = args[1..].iter().position(|a| a == "--") {
                    args[1 + sep_idx + 1..].join(" ")
                } else {
                    args[1..]
                        .iter()
                        .filter(|a| a.as_str() != "--exec")
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                let bound_summary = read_cdsrc_private_bindings(ctx.files);
                let mut lines = vec![
                    "[cds] - binding services from .cdsrc-private.json (profile: hybrid)..."
                        .to_owned(),
                ];
                if bound_summary.is_empty() {
                    lines.push(format!(
                        "  VCAP_SERVICES bound from Cloud Foundry space '{}/{}'",
                        ctx.topology.target.cf_org, ctx.topology.target.cf_space
                    ));
                } else {
                    for (kind, inst, key) in &bound_summary {
                        lines.push(format!(
                            "  bound {kind:<6} -> {inst}:{key} (VCAP_SERVICES injected)"
                        ));
                    }
                }
                let cmd_lower = exec_cmd.to_ascii_lowercase();
                if cmd_lower.contains("approuter")
                    || cmd_lower.contains("npm start")
                    || cmd_lower.contains("router")
                    || exec_cmd.is_empty()
                {
                    lines.push(format!(
                        "[cds] - executing '{}' with bound VCAP_SERVICES...",
                        if exec_cmd.is_empty() {
                            "npm start --prefix app/router"
                        } else {
                            exec_cmd.as_str()
                        }
                    ));
                    lines.push(
                        "Application Router listening on http://localhost:5000 (VCAP_SERVICES bound) ... OK"
                            .to_owned(),
                    );
                } else {
                    lines.push(format!(
                        "[cds] - executing '{exec_cmd}' with bound VCAP_SERVICES ... OK"
                    ));
                }
                return LineExecOutcome {
                    exit_code: 0,
                    output: lines,
                    is_json: false,
                    is_success: true,
                    cleared: false,
                };
            }

            // Collect `-2 <svc>[:<key>]` / `--to <svc>[:<key>]` specs
            let mut specs: Vec<String> = Vec::new();
            let mut i = 1usize;
            while i < args.len() {
                let a = args[i].as_str();
                if a == "-2" || a == "--to" {
                    if let Some(val) = args.get(i + 1) {
                        for part in val.split(',') {
                            if !part.trim().is_empty() {
                                specs.push(part.trim().to_owned());
                            }
                        }
                        i += 2;
                        continue;
                    }
                } else if let Some(val) = a
                    .strip_prefix("-2=")
                    .or_else(|| a.strip_prefix("--to="))
                {
                    for part in val.split(',') {
                        if !part.trim().is_empty() {
                            specs.push(part.trim().to_owned());
                        }
                    }
                } else if !a.starts_with('-') {
                    specs.push(a.to_owned());
                }
                i += 1;
            }

            if specs.is_empty() {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec![
                        "Usage: cds bind -2 <service>[:<key>] | cds bind --exec -- <command>"
                            .to_owned(),
                    ],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }

            let mut cdsrc: Value = find_ws_file(ctx.files, ".cdsrc-private.json")
                .and_then(|f| serde_json::from_str(&f.content).ok())
                .unwrap_or_else(|| json!({ "requires": { "[hybrid]": {} } }));

            let api = ctx
                .topology
                .active_subaccount()
                .and_then(|s| s.cf_org.as_ref())
                .map(|o| o.api_endpoint.clone())
                .unwrap_or_else(|| "https://api.cf.eu10.hana.ondemand.com".to_owned());
            let org = ctx.topology.target.cf_org.clone();
            let space = ctx.topology.target.cf_space.clone();

            let mut out_lines = Vec::new();
            for spec in &specs {
                let (svc_name, key_name) = match spec.split_once(':') {
                    Some((s, k)) => (s.trim(), k.trim()),
                    None => (spec.trim(), "default"),
                };
                let lower = svc_name.to_ascii_lowercase();
                let (bind_key, kind) = if lower.contains("auth")
                    || lower.contains("xsuaa")
                    || lower.contains("uaa")
                {
                    ("auth", "xsuaa")
                } else if lower.contains("hana")
                    || lower.contains("hdi")
                    || lower.contains("db")
                    || lower.contains("dev")
                {
                    ("db", "hana-cloud")
                } else if lower.contains("dest") {
                    ("destination", "destination")
                } else {
                    (svc_name, "managed")
                };

                let binding_entry = json!({
                    "binding": {
                        "type": "cf",
                        "apiEndpoint": api,
                        "org": org,
                        "space": space,
                        "instance": svc_name,
                        "key": key_name
                    },
                    "kind": kind,
                    "vcap": { "name": svc_name }
                });
                if let Some(root) = cdsrc.as_object_mut() {
                    let reqs = root
                        .entry("requires".to_owned())
                        .or_insert_with(|| json!({}));
                    if let Some(req_obj) = reqs.as_object_mut() {
                        let hybrid = req_obj
                            .entry("[hybrid]".to_owned())
                            .or_insert_with(|| json!({}));
                        if let Some(hyb_obj) = hybrid.as_object_mut() {
                            hyb_obj.insert(bind_key.to_owned(), binding_entry);
                        }
                    }
                }
                out_lines.push(format!(
                    "Binding '{bind_key}' ({kind}) to Cloud Foundry service '{svc_name}' (key: '{key_name}') in {org}/{space} ... OK"
                ));
            }

            let pretty_lines = json_lines(&cdsrc);
            let _ = write_vfs_file(
                ctx.files,
                ".cdsrc-private.json",
                &pretty_lines,
                RedirectMode::Truncate,
            );
            out_lines.push("Saved hybrid binding to .cdsrc-private.json".to_owned());

            LineExecOutcome {
                exit_code: 0,
                output: out_lines,
                is_json: false,
                is_success: true,
                cleared: false,
            }
        }
        "watch" | "serve" | "run" => {
            let profile = flag_value(&args[1..], &["--profile", "-p"]).unwrap_or("development");
            let bindings = read_cdsrc_private_bindings(ctx.files);
            let services = discover_cds_watch_services(ctx.files);
            let has_xsuaa = profile.eq_ignore_ascii_case("hybrid")
                || bindings.iter().any(|(k, _, _)| k == "auth")
                || find_ws_file(ctx.files, "xs-security.json").is_some();
            let db_desc = if let Some((_, inst, key)) = bindings.iter().find(|(k, _, _)| k == "db")
            {
                format!("hana-cloud (hybrid binding: {inst}:{key})")
            } else if profile.eq_ignore_ascii_case("hybrid") {
                "hana-cloud (hybrid profile)".to_owned()
            } else {
                "sqlite (:memory:)".to_owned()
            };

            let mut lines = vec![
                format!("[cds] - cds watch --profile {profile} (SAP Business AI Platform Sandbox)"),
                format!(
                    "[cds] - loaded model from {} file(s)",
                    ctx.files
                        .iter()
                        .filter(|f| f.name.to_ascii_lowercase().ends_with(".cds"))
                        .count()
                        .max(2)
                ),
                format!("[cds] - connect to db > {db_desc}"),
                format!(
                    "[cds] - using authentication > {}",
                    if has_xsuaa {
                        "xsuaa (OAuth 2.0 service on SAP platform)"
                    } else {
                        "mocked"
                    }
                ),
            ];
            for (svc_name, path, entities) in &services {
                lines.push(format!("[cds] - serving {svc_name} {{ path: '{path}' }}"));
                lines.push(format!("  - {path}/$metadata"));
                for ent in entities {
                    lines.push(format!("  - {path}/{ent}"));
                }
            }
            lines.push("[cds] - server listening on { url: 'http://localhost:4004' } ... OK".to_owned());

            LineExecOutcome {
                exit_code: 0,
                output: lines,
                is_json: false,
                is_success: true,
                cleared: false,
            }
        }
        other => LineExecOutcome {
            exit_code: 1,
            output: vec![format!(
                "Unsupported 'cds' subcommand '{other}'. Run 'cds --help' to list supported commands."
            )],
            is_json: false,
            is_success: false,
            cleared: false,
        },
    }
}

fn read_cdsrc_private_bindings(files: &[WorkspaceFile]) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let Some(ws) = find_ws_file(files, ".cdsrc-private.json") else {
        return out;
    };
    let Ok(val) = serde_json::from_str::<Value>(&ws.content) else {
        return out;
    };
    if let Some(hybrid) = val.pointer("/requires/[hybrid]").and_then(Value::as_object) {
        for (kind, entry) in hybrid {
            let inst = entry
                .pointer("/binding/instance")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let key = entry
                .pointer("/binding/key")
                .and_then(Value::as_str)
                .unwrap_or("default");
            out.push((kind.clone(), inst.to_owned(), key.to_owned()));
        }
    }
    out
}

fn exec_npm(
    full_cmd: &str,
    line_no: usize,
    args: &[String],
    ctx: &mut ShellCtx<'_>,
) -> LineExecOutcome {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" || args[0] == "help" {
        return LineExecOutcome {
            exit_code: 0,
            output: vec![
                "Node.js Package Manager (`npm`) — SAP Business AI Platform Sandbox".to_owned(),
                "Supported commands:".to_owned(),
                "  npm install [-g] [<package>...]".to_owned(),
                "  npm i [<package>...] | npm add <package> | npm ci".to_owned(),
                "  npm start | npm run <script> | npm --version".to_owned(),
            ],
            is_json: false,
            is_success: false,
            cleared: false,
        };
    }

    match args[0].as_str() {
        "--version" | "-v" | "version" => LineExecOutcome {
            exit_code: 0,
            output: vec!["10.9.2".to_owned()],
            is_json: false,
            is_success: false,
            cleared: false,
        },
        "install" | "i" | "add" | "ci" => {
            let mut lines = Vec::new();
            let is_global = args[1..].iter().any(|a| a == "-g" || a == "--global");
            if let Some(save_flag) = args[1..].iter().find(|a| a.as_str() == "--save" || a.as_str() == "-S") {
                let msg = "Flag '--save' is unnecessary since npm 5 (dependencies are saved to package.json automatically).";
                let col = full_cmd.find(save_flag.as_str()).map(|i| i + 1).unwrap_or(1);
                ctx.console
                    .push(ConsoleLevel::Warn, format!("[NPM_DEPRECATED_SAVE] {msg}"));
                ctx.diagnostics.push(PlaygroundDiagnostic {
                    code: "NPM_DEPRECATED_SAVE".to_owned(),
                    severity: DiagnosticSeverity::Warning,
                    message: msg.to_owned(),
                    file: "cli".to_owned(),
                    line: line_no,
                    column: col,
                    end_line: Some(line_no),
                    end_column: Some(col + save_flag.len()),
                    quick_fix: Some(QuickFix {
                        title: "Remove unnecessary '--save' flag".to_owned(),
                        edits: vec![TextEdit {
                            file: "cli".to_owned(),
                            start_line: line_no,
                            start_col: col,
                            end_line: line_no,
                            end_col: col + save_flag.len(),
                            replacement: String::new(),
                        }],
                    }),
                });
                lines.push(format!("warning: {msg}"));
            }

            let pkgs: Vec<&str> = args[1..]
                .iter()
                .filter(|a| !a.starts_with('-'))
                .map(String::as_str)
                .collect();

            if is_global {
                let pkg_list = if pkgs.is_empty() {
                    "(global tools)".to_owned()
                } else {
                    pkgs.join(", ")
                };
                let count = (pkgs.len().max(1)) * 12;
                lines.push(format!("Installing global package(s): {pkg_list}"));
                lines.push(format!("added {count} packages globally in 1.2s ... OK"));
            } else if pkgs.is_empty() {
                lines.push("added 84 packages, and audited 85 packages in 1.4s".to_owned());
                lines.push("found 0 vulnerabilities ... OK".to_owned());
            } else {
                let count = pkgs.len() * 6;
                lines.push(format!("Installed package(s): {}", pkgs.join(", ")));
                lines.push(format!(
                    "added {count} packages, and audited {} packages in 1.1s",
                    85 + count
                ));
                lines.push("found 0 vulnerabilities ... OK".to_owned());
            }

            LineExecOutcome {
                exit_code: 0,
                output: lines,
                is_json: false,
                is_success: true,
                cleared: false,
            }
        }
        "start" => {
            let prefix = flag_value(&args[1..], &["--prefix"]);
            let is_approuter = prefix.is_some_and(|p| p.contains("router"))
                || (find_ws_file(ctx.files, "xs-app.json").is_some()
                    && !ctx
                        .files
                        .iter()
                        .any(|f| f.name.to_ascii_lowercase().ends_with(".cds")));
            let lines = if is_approuter {
                vec![
                    "> approuter@1.0.0 start".to_owned(),
                    "> node node_modules/@sap/approuter/approuter.js".to_owned(),
                    "Application Router listening on http://localhost:5000 ... OK".to_owned(),
                ]
            } else {
                let proj = infer_project_name(ctx.files);
                vec![
                    format!("> {proj}@1.0.0 start"),
                    "> cds-serve".to_owned(),
                    "[cds] - serving CatalogService { path: '/odata/v4/catalog' }".to_owned(),
                    "[cds] - server listening on { url: 'http://localhost:4004' } ... OK"
                        .to_owned(),
                ]
            };
            LineExecOutcome {
                exit_code: 0,
                output: lines,
                is_json: false,
                is_success: true,
                cleared: false,
            }
        }
        "run" => {
            let script = args.get(1).map(String::as_str).unwrap_or("");
            if script.is_empty() {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec!["Usage: npm run <script>".to_owned()],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
            let proj = infer_project_name(ctx.files);
            LineExecOutcome {
                exit_code: 0,
                output: vec![
                    format!("> {proj}@1.0.0 {script}"),
                    format!("Completed npm script '{script}' ... OK"),
                ],
                is_json: false,
                is_success: true,
                cleared: false,
            }
        }
        other => LineExecOutcome {
            exit_code: 1,
            output: vec![format!(
                "Unsupported 'npm' subcommand '{other}'. Supported: install, i, add, ci, start, run, --version."
            )],
            is_json: false,
            is_success: false,
            cleared: false,
        },
    }
}

fn exec_git(args: &[String], ctx: &mut ShellCtx<'_>) -> LineExecOutcome {
    if args.is_empty() || args[0] == "--help" || args[0] == "-h" || args[0] == "help" {
        return LineExecOutcome {
            exit_code: 0,
            output: vec![
                "Git CLI Simulator — SAP Business AI Platform Sandbox".to_owned(),
                "Supported commands:".to_owned(),
                "  git init [-b <branch>]".to_owned(),
                "  git status".to_owned(),
                "  git add <path|.|-A>".to_owned(),
                "  git commit -m \"<message>\"".to_owned(),
                "  git log [--oneline] [-n <count>]".to_owned(),
                "  git branch".to_owned(),
            ],
            is_json: false,
            is_success: false,
            cleared: false,
        };
    }

    match args[0].as_str() {
        "--version" | "-v" | "version" => LineExecOutcome {
            exit_code: 0,
            output: vec!["git version 2.47.0 (sandbox)".to_owned()],
            is_json: false,
            is_success: false,
            cleared: false,
        },
        "init" => {
            let branch = flag_value(&args[1..], &["-b", "--initial-branch"])
                .unwrap_or("main")
                .to_owned();
            let already = ctx.git.initialized;
            ctx.git.initialized = true;
            if ctx.git.branch.is_empty() || !already {
                ctx.git.branch = branch;
            }
            let msg = if already {
                format!(
                    "Reinitialized existing Git repository in {}/.git/",
                    ctx.cwd
                )
            } else {
                format!("Initialized empty Git repository in {}/.git/", ctx.cwd)
            };
            LineExecOutcome {
                exit_code: 0,
                output: vec![msg],
                is_json: false,
                is_success: true,
                cleared: false,
            }
        }
        "status" => {
            if !ctx.git.initialized {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec![
                        "fatal: not a git repository (or any of the parent directories): .git"
                            .to_owned(),
                    ],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
            let branch = if ctx.git.branch.is_empty() {
                "main"
            } else {
                ctx.git.branch.as_str()
            };
            let mut lines = vec![format!("On branch {branch}")];
            if ctx.git.commits.is_empty() {
                lines.push("No commits yet".to_owned());
            }
            if !ctx.git.staged.is_empty() {
                lines.push("Changes to be committed:".to_owned());
                for f in &ctx.git.staged {
                    lines.push(format!("  new file:   {f}"));
                }
            }
            let committed_files: Vec<&str> = ctx
                .git
                .commits
                .iter()
                .flat_map(|c| c.files.iter().map(String::as_str))
                .collect();
            let untracked: Vec<&str> = ctx
                .files
                .iter()
                .map(|f| f.name.as_str())
                .filter(|n| {
                    !ctx.git.staged.iter().any(|s| s == n || s == ".")
                        && !committed_files.contains(n)
                })
                .collect();
            if !untracked.is_empty() {
                lines.push("Untracked files:".to_owned());
                for u in &untracked {
                    lines.push(format!("  {u}"));
                }
            }
            if ctx.git.staged.is_empty() && untracked.is_empty() {
                lines.push("nothing to commit, working tree clean".to_owned());
            }
            LineExecOutcome {
                exit_code: 0,
                output: lines,
                is_json: false,
                is_success: false,
                cleared: false,
            }
        }
        "add" => {
            if !ctx.git.initialized {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec![
                        "fatal: not a git repository (or any of the parent directories): .git"
                            .to_owned(),
                    ],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
            if args.len() < 2 {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec!["Nothing specified, nothing added. Try 'git add .'.".to_owned()],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
            let stage_all = args[1..]
                .iter()
                .any(|a| a == "." || a == "-A" || a == "--all");
            if stage_all {
                if ctx.files.is_empty() {
                    if !ctx.git.staged.iter().any(|s| s == ".") {
                        ctx.git.staged.push(".".to_owned());
                    }
                } else {
                    for f in ctx.files.iter() {
                        if !ctx.git.staged.contains(&f.name) {
                            ctx.git.staged.push(f.name.clone());
                        }
                    }
                }
            } else {
                for target in &args[1..] {
                    if target.starts_with('-') {
                        continue;
                    }
                    let clean = target.trim_start_matches("./");
                    if !ctx.git.staged.iter().any(|s| s == clean) {
                        ctx.git.staged.push(clean.to_owned());
                    }
                }
            }
            LineExecOutcome {
                exit_code: 0,
                output: vec![format!(
                    "Staged {} file(s) for commit ... OK",
                    ctx.git.staged.len()
                )],
                is_json: false,
                is_success: true,
                cleared: false,
            }
        }
        "commit" => {
            if !ctx.git.initialized {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec![
                        "fatal: not a git repository (or any of the parent directories): .git"
                            .to_owned(),
                    ],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
            let auto_stage = args[1..]
                .iter()
                .any(|a| a == "-a" || a == "--all" || a == "-am");
            if auto_stage && ctx.git.staged.is_empty() {
                if ctx.files.is_empty() {
                    ctx.git.staged.push(".".to_owned());
                } else {
                    for f in ctx.files.iter() {
                        ctx.git.staged.push(f.name.clone());
                    }
                }
            }
            let message = flag_value(&args[1..], &["-m", "--message", "-am"]);
            let Some(msg) = message else {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec!["Usage: git commit -m \"<commit message>\"".to_owned()],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            };
            if ctx.git.staged.is_empty() {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec![
                        "nothing to commit (use 'git add .' to stage files before committing)"
                            .to_owned(),
                    ],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
            let commit_num = ctx.git.commits.len() + 1;
            let full_uuid = deterministic_uuid(&format!("git-commit:{commit_num}:{msg}"));
            let short_sha: String = full_uuid.chars().filter(|&c| c != '-').take(7).collect();
            let staged_files = std::mem::take(&mut ctx.git.staged);
            let file_count = staged_files.len();
            let line_count: usize = ctx
                .files
                .iter()
                .filter(|f| staged_files.contains(&f.name))
                .map(|f| f.content.lines().count())
                .sum::<usize>()
                .max(file_count);
            let is_root = ctx.git.commits.is_empty();
            let branch = if ctx.git.branch.is_empty() {
                "main"
            } else {
                ctx.git.branch.as_str()
            };
            ctx.git.commits.push(SimulatedGitCommit {
                sha: short_sha.clone(),
                message: msg.to_owned(),
                author: ctx.topology.target.user.clone(),
                files: staged_files,
            });
            let header = if is_root {
                format!("[{branch} (root-commit) {short_sha}] {msg}")
            } else {
                format!("[{branch} {short_sha}] {msg}")
            };
            LineExecOutcome {
                exit_code: 0,
                output: vec![
                    header,
                    format!(" {file_count} file(s) changed, {line_count} insertions(+)"),
                ],
                is_json: false,
                is_success: true,
                cleared: false,
            }
        }
        "log" => {
            if !ctx.git.initialized {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec![
                        "fatal: not a git repository (or any of the parent directories): .git"
                            .to_owned(),
                    ],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
            if ctx.git.commits.is_empty() {
                let branch = if ctx.git.branch.is_empty() {
                    "main"
                } else {
                    ctx.git.branch.as_str()
                };
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec![format!(
                        "fatal: your current branch '{branch}' does not have any commits yet"
                    )],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
            let oneline = args[1..].iter().any(|a| a == "--oneline");
            let max_n = flag_value(&args[1..], &["-n"])
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(ctx.git.commits.len());
            let mut lines = Vec::new();
            for commit in ctx.git.commits.iter().rev().take(max_n) {
                if oneline {
                    lines.push(format!("{} {}", commit.sha, commit.message));
                } else {
                    lines.push(format!("commit {}", commit.sha));
                    lines.push(format!("Author: {}", commit.author));
                    lines.push("Date:   2027-01-02T00:00:00Z".to_owned());
                    lines.push(format!("    {}", commit.message));
                }
            }
            LineExecOutcome {
                exit_code: 0,
                output: lines,
                is_json: false,
                is_success: false,
                cleared: false,
            }
        }
        "branch" => {
            if !ctx.git.initialized {
                return LineExecOutcome {
                    exit_code: 1,
                    output: vec![
                        "fatal: not a git repository (or any of the parent directories): .git"
                            .to_owned(),
                    ],
                    is_json: false,
                    is_success: false,
                    cleared: false,
                };
            }
            let branch = if ctx.git.branch.is_empty() {
                "main"
            } else {
                ctx.git.branch.as_str()
            };
            LineExecOutcome {
                exit_code: 0,
                output: vec![format!("* {branch}")],
                is_json: false,
                is_success: false,
                cleared: false,
            }
        }
        other => LineExecOutcome {
            exit_code: 1,
            output: vec![format!(
                "Unsupported 'git' subcommand '{other}'. Supported: init, status, add, commit, log, branch."
            )],
            is_json: false,
            is_success: false,
            cleared: false,
        },
    }
}
