//! Project filesystem loader, `blok.json`, secret connections store, and dynamic workflow JSON Schema generator.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use blok_domain::{
    BlokError, ConnectionBudget, ErrorCategory, NodeContract, ProjectRuntimeConfig, Workflow,
    workflow_id,
};
use blok_engine::KeepValues;
use blok_server::studio_api::{WorkflowSource, WorkflowSources};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Opt-in modular observability configuration stored under `blok.json` (`observability`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectObservabilityConfig {
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub modules: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_tier: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otlp_endpoint: Option<String>,
    /// Where the `dashboards` module's dashboards go: `grafana` (absent) or `blok` (Studio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dashboards_backend: Option<String>,
    /// Who keeps the `metrics` module's series: `prometheus` (absent: something scrapes
    /// `/metrics`) or `blok` (the app keeps them itself).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metrics_backend: Option<String>,
    /// Where the `logging` module's lines go: `stderr` (absent) or `blok` (also kept and
    /// indexed by the app).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logging_backend: Option<String>,
    /// How this app's alert rules differ from BLOK's.
    #[serde(default, skip_serializing_if = "AlertTuning::is_empty")]
    pub alerts: AlertTuning,
    /// The app's own gauges, each a query of `queries/` read when `/metrics` is scraped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub metrics: Vec<AppMetric>,
    /// Which runs keep their steps' inputs and outputs for Studio (BLOK-434): every one in
    /// `dev` and none under `serve` when absent; `BLOK_KEEP_VALUES` wins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_values: Option<KeepValues>,
}

/// `{ "name": "payments_unknown", "query": "ops/unknown-payments", "help"?: ".." }`: the query's
/// column `value` is the gauge, its other columns are labels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppMetric {
    pub name: String,
    /// `queries/<query>.sql`, with no `:parameter`.
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
}

/// `"alerts": { "ignoreCodes": ["card_declined"], "severity": { "BlokStepRetries": "critical" } }`:
/// kept in blok.json, so writing the rules again (`blokctl obs add`, `upgrade`) keeps them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertTuning {
    /// Error codes that are answers of the business, not failures: left out of the error rate.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub ignore_codes: BTreeSet<String>,
    /// Another severity for a rule, by its name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub severity: BTreeMap<String, String>,
}

impl AlertTuning {
    pub fn is_empty(&self) -> bool {
        self.ignore_codes.is_empty() && self.severity.is_empty()
    }

    /// `expr` without the ignored codes: `{status="error"}` counts only the others.
    pub fn expr(&self, expr: &str) -> String {
        if self.ignore_codes.is_empty() {
            return expr.to_owned();
        }
        let codes: Vec<&str> = self.ignore_codes.iter().map(String::as_str).collect();
        let kept = format!("{{status=\"error\",code!~\"{}\"}}", codes.join("|"));
        expr.replace("{status=\"error\"}", &kept)
    }

    /// The severity of the rule `alert`, `usual` unless the app gives another.
    pub fn severity<'a>(&'a self, alert: &str, usual: &'a str) -> &'a str {
        self.severity.get(alert).map_or(usual, String::as_str)
    }

    /// Refuses a code or severity that is not a plain word, and a rule not in `rules`: a typo
    /// would silently leave the rule as it was.
    pub fn check(&self, rules: &[&str]) -> Result<(), BlokError> {
        let word = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        };
        let refuse = |message: String| Err(BlokError::invalid_input(message, "cli.obs"));
        if let Some(bad) = self.ignore_codes.iter().find(|c| !word(c)) {
            return refuse(format!(
                "blok.json observability.alerts.ignoreCodes: \"{bad}\" is not an error code."
            ));
        }
        for (alert, severity) in &self.severity {
            if !rules.contains(&alert.as_str()) {
                return refuse(format!(
                    "blok.json observability.alerts.severity: no rule is named \"{alert}\". The rules: {}.",
                    rules.join(", ")
                ));
            }
            if !word(severity) {
                return refuse(format!(
                    "blok.json observability.alerts.severity.{alert}: \"{severity}\" is not one word."
                ));
            }
        }
        Ok(())
    }
}

impl ProjectObservabilityConfig {
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
            && self.stack_tier.is_none()
            && self.otlp_endpoint.is_none()
            && self.dashboards_backend.is_none()
            && self.metrics_backend.is_none()
            && self.logging_backend.is_none()
            && self.alerts.is_empty()
            && self.metrics.is_empty()
            && self.keep_values.is_none()
    }

    pub fn has(&self, module_id: &str) -> bool {
        self.modules.contains(module_id)
    }

    /// Whether the app keeps its own series (`obs add metrics --backend blok`).
    pub fn keeps_metrics(&self) -> bool {
        self.has("metrics") && self.metrics_backend.as_deref() == Some("blok")
    }

    /// Whether the app keeps its own log lines (`obs add logging --backend blok`).
    pub fn keeps_logs(&self) -> bool {
        self.has("logging") && self.logging_backend.as_deref() == Some("blok")
    }
}

/// Optional project-wide defaults stored under `blok.json` (`defaults`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDefaultsConfig {
    /// Default HTTP status mapping for declared business error codes (merged into HTTP workflows
    /// unless overridden per workflow).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub http_errors: BTreeMap<String, u16>,
    /// What every HTTP workflow's `response` gets (its own value wins).
    #[serde(default, skip_serializing_if = "ProjectResponseDefaults::is_empty")]
    pub response: ProjectResponseDefaults,
    /// The shape of errors on the wire, by route prefix (a route's own `errorBody` wins).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub error_body: Vec<blok_domain::ErrorBodyOfPrefix>,
    /// Which other sites' pages may call, by route prefix (a route's own `cors` wins).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cors: Vec<blok_domain::CorsOfPrefix>,
    /// The look of the pages `trigger.http.form` serves (the form's own wins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<blok_domain::FormLook>,
    /// How long a whole run of a workflow with no `timeout` of its own may take (BLOK-421).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<blok_domain::RunTimeout>,
}

impl ProjectDefaultsConfig {
    pub fn is_empty(&self) -> bool {
        self.http_errors.is_empty()
            && self.response.is_empty()
            && self.error_body.is_empty()
            && self.cors.is_empty()
            && self.form.is_none()
            && self.timeout.is_none()
    }
}

/// `defaults.response` in blok.json: headers (`${}` templates) every http route answers with,
/// security headers say, unless the route or its node's `$http` answer sets the same name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectResponseDefaults {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

impl ProjectResponseDefaults {
    pub fn is_empty(&self) -> bool {
        self.headers.is_empty()
    }
}

/// `"inertia"` in blok.json: props every page shares (`${}` templates, a page's own result wins),
/// the component that renders a failed page (`{ status, error, message }` as props) and the
/// login page a page route sends a visitor who is not signed in to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectInertiaConfig {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub share: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_page: Option<String>,
    /// Where a page route sends a visitor who is not signed in (`/login`), instead of a 401.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    /// Every page is encrypted in the browser's history (a route's `encryptHistory` wins).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub encrypt_history: bool,
}

impl ProjectInertiaConfig {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Root project manifest saved at `blok.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlokProjectConfig {
    /// The schema an editor checks this file against (`blokctl init` writes the published v1 one).
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub name: String,
    pub version: String,
    /// The BLOK release the project was created or last upgraded with (`blokctl upgrade` reads
    /// it to show the notes of every release since, and writes it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blok: Option<String>,
    #[serde(default)]
    pub runtimes: ProjectRuntimeConfig,
    #[serde(default, skip_serializing_if = "ProjectObservabilityConfig::is_empty")]
    pub observability: ProjectObservabilityConfig,
    #[serde(default, skip_serializing_if = "ProjectDefaultsConfig::is_empty")]
    pub defaults: ProjectDefaultsConfig,
    #[serde(default, skip_serializing_if = "ProjectInertiaConfig::is_empty")]
    pub inertia: ProjectInertiaConfig,
    /// Process environment variables workflows may read as `${env.NAME}`, besides every
    /// `BLOK_PUBLIC_*` variable. Nothing else from the process environment reaches a workflow:
    /// secrets belong in node `connections` (S10), never in `env`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    /// How long finished runs are kept (ADR 0029), kept as written so saving blok.json keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<serde_json::Value>,
    /// Key names the logs and the Studio run API hide, besides `blok_engine::DEFAULT_REDACT_KEYS`
    /// (ADR 0030). Matched at any depth, ignoring case, `_` and `-`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub redact: Vec<String>,
    /// Request headers no run stores, not even while it is open (ADR 0030 addendum): a retry or a
    /// resume reads `"[REDACTED]"` in their place. Matched whole, ignoring case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub never_store: Vec<String>,
    /// What `blokctl check` does with an import that leaves its node's folder without being
    /// declared in `uses`: `warn` (unset), `strict` (fails the check) or `off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<IsolationMode>,
    /// What `blokctl check` does with the workflow verifier's findings (ADR 0041): `warn`
    /// (unset), `strict` (fails the check) or `off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<IsolationMode>,
    /// Verifier rules a workflow accepts on purpose, by workflow id:
    /// `{ "workflows/notify@1": ["no-undo"] }`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub verify_allow: BTreeMap<String, Vec<String>>,
    /// Which node does each family interface a step names (ADR 0045):
    /// `{ "email/send@1": "resend/send-email@1" }`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<String, String>,
    /// What `blokctl check` does with a node that strays from the catalog node standard's errors
    /// (ADR 0045): `warn` (unset), `strict` (fails the check) or `off`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standard: Option<IsolationMode>,
    /// The project's services (ADR 0038): at a project's root, each one a BLOK app in its own
    /// folder (`path`) that `blokctl check`, `dev` and `cloud deploy` take in turn; in any app, the
    /// services its `http/request@1` steps call by name (`url`, unless `BLOK_SERVICE_<NAME>_URL`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub services: BTreeMap<String, ProjectService>,
    /// Calls all replicas together may make with a connection, by its name (CORE-14):
    /// `{ "asaas": { "limit": 25000, "per": "12h" } }`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub budgets: BTreeMap<String, ConnectionBudget>,
    /// What AI models cost and may cost (BLOK-424).
    #[serde(default, skip_serializing_if = "blok_domain::AiConfig::is_empty")]
    pub ai: blok_domain::AiConfig,
    /// Limits spent by every route under their paths, by name (ADR 0070):
    /// `{ "api": { "paths": ["/api/*"], "limit": 750, "refill": 250, "per": "10s" } }`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rate_limits: BTreeMap<String, blok_domain::NamedLimit>,
    /// The server behind `POST /mcp` (BLOK-363).
    #[serde(
        default,
        skip_serializing_if = "blok_domain::McpServerConfig::is_empty"
    )]
    pub mcp: blok_domain::McpServerConfig,
    /// `"realtime": { "backplane": "postgres", "authorize": { "page:": "pages/channel@1" } }`:
    /// rooms that reach every replica (BLOK-137) and who may use them (BLOK-233).
    #[serde(default, skip_serializing_if = "ProjectRealtimeConfig::is_empty")]
    pub realtime: ProjectRealtimeConfig,
    /// `"connections": { "store": "env" | "db" | "cloud", "cacheSeconds": 60 }`: where `serve`
    /// and `dev` read connections from (CLOUD-21, ADR 0055).
    #[serde(default, skip_serializing_if = "ProjectConnectionsConfig::is_empty")]
    pub connections: ProjectConnectionsConfig,
    /// Who may use a route, by name (ADR 0060); a route picks one in `auth.access`. With any rule,
    /// a route that names none does not load.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub access: BTreeMap<String, blok_domain::AccessRule>,
    /// `"edge"`: `blokctl serve` listens on :443 and :80 in front of the app (P1-7), kept as
    /// written; `commands::edge::config::ProjectEdge` reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edge: Option<serde_json::Value>,
    /// `"studio": { "git": { "repository": "owner/name" } }`: where a Studio on a server writes
    /// (BLOK-458).
    #[serde(default, skip_serializing_if = "ProjectStudioConfig::is_empty")]
    pub studio: ProjectStudioConfig,
}

/// `"studio"` in blok.json.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectStudioConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<StudioGit>,
}

impl ProjectStudioConfig {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.git.is_none()
    }
}

/// The repository `blokctl studio serve` writes the workflows of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StudioGit {
    /// Where it is: `github` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<StudioServer>,
    /// The address of a GitLab or a Bitbucket of one's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// `owner/name`; on GitLab with every group it is in.
    pub repository: String,
    /// The branch that is deployed: `main` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The project's folder in the repository; its top when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// How "Publish" gets there: `pull_request` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publish: Option<StudioPublish>,
    /// The connection whose `token` writes there: `studio-git` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<String>,
    /// GitHub Enterprise's API, such as `https://git.example.com/api/v3`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<String>,
}

/// The Git server a repository is at (CLOUD-627).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudioServer {
    /// github.com, or a GitHub Enterprise by its `api`.
    #[default]
    #[serde(rename = "github")]
    GitHub,
    #[serde(rename = "gitlab")]
    GitLab,
    /// bitbucket.org.
    Bitbucket,
    /// Bitbucket Data Center.
    BitbucketServer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudioPublish {
    PullRequest,
    Merge,
}

/// `"connections"` in blok.json: the connection store (CLOUD-21).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectConnectionsConfig {
    /// `env` (unset): read once at boot; `db`: the app's database; `cloud`: BLOK Cloud.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store: Option<ConnectionStoreKind>,
    /// How long a resolved connection is reused before the store is asked again (default 60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_seconds: Option<u64>,
    /// How many days the `db` store keeps its read log (default 90).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_log_days: Option<u64>,
    /// Connections whose token BLOK gets and renews by OAuth, by name (BLOK-414).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub accounts: BTreeMap<String, crate::connection_store::accounts::AccountConfig>,
}

impl ProjectConnectionsConfig {
    /// Whether anything of it is kept in the project's database.
    pub fn uses_db(&self) -> bool {
        self.store == Some(ConnectionStoreKind::Db) || !self.accounts.is_empty()
    }

    /// What is wrong with its accounts.
    pub fn problems(&self) -> Vec<String> {
        let accounts = self.accounts.iter();
        accounts.flat_map(|(name, a)| a.problems(name)).collect()
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Where connections live.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionStoreKind {
    #[default]
    Env,
    Db,
    Cloud,
}

/// One entry of `blok.json` `services`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectService {
    /// The service's folder, relative to this blok.json, holding its own blok.json.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Where the service answers when no `BLOK_SERVICE_<NAME>_URL` says otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Whether the service gets a public URL on BLOK Cloud; the others are reachable only by the
    /// project's own services.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub public: bool,
    /// The port `blokctl dev` runs it on (default: the next free one after the root's).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// The process variable holding a service's base URL: `BLOK_SERVICE_PAYMENTS_API_URL` for
/// `payments-api`.
pub fn service_url_var(name: &str) -> String {
    format!(
        "BLOK_SERVICE_{}_URL",
        blok_engine::nodes::request::service_key(name)
    )
}

/// How `blokctl check` treats a node that reaches outside its folder (`blok.json` `isolation`),
/// and the workflow verifier's findings (`verify`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IsolationMode {
    #[default]
    Warn,
    Strict,
    Off,
}

/// `"realtime"` in blok.json.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectRealtimeConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backplane: Option<RealtimeBackplaneKind>,
    /// Channel prefix to the id of the node that decides who may use those channels (BLOK-233).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub authorize: BTreeMap<String, String>,
    /// The Socket.IO endpoint for clients that speak nothing else (ADR 0066).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socketio: Option<blok_server::SocketIoConfig>,
}

impl ProjectRealtimeConfig {
    pub fn is_empty(&self) -> bool {
        self.backplane.is_none() && self.authorize.is_empty() && self.socketio.is_none()
    }
}

/// How realtime rooms reach other replicas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RealtimeBackplaneKind {
    Local,
    Postgres,
}

/// Prefix that exposes a process environment variable to workflows without declaring it.
pub const PUBLIC_ENV_PREFIX: &str = "BLOK_PUBLIC_";

impl BlokProjectConfig {
    /// Filters the process environment down to what workflows may read as `${env.*}`:
    /// `BLOK_PUBLIC_*` variables plus the names listed in `blok.json` `env`.
    pub fn workflow_env<I>(&self, vars: I) -> BTreeMap<String, String>
    where
        I: IntoIterator<Item = (String, String)>,
    {
        vars.into_iter()
            .filter(|(name, _)| self.exposes_env(name))
            .collect()
    }

    /// Whether a workflow may read the environment variable `name`.
    pub fn exposes_env(&self, name: &str) -> bool {
        name.starts_with(PUBLIC_ENV_PREFIX) || self.env.iter().any(|allowed| allowed == name)
    }

    /// Base URL of every service a step may call by name: each `BLOK_SERVICE_<NAME>_URL` of the
    /// process, else the `url` the service has in `blok.json`. Keyed as `service_key` keys them.
    pub fn service_urls<I>(&self, vars: I) -> BTreeMap<String, String>
    where
        I: IntoIterator<Item = (String, String)>,
    {
        let mut urls: BTreeMap<String, String> = self
            .services
            .iter()
            .filter_map(|(name, s)| {
                Some((
                    blok_engine::nodes::request::service_key(name),
                    s.url.clone()?,
                ))
            })
            .collect();
        for (name, value) in vars {
            let key = name
                .strip_prefix("BLOK_SERVICE_")
                .and_then(|rest| rest.strip_suffix("_URL"));
            if let Some(key) = key.filter(|k| !k.is_empty())
                && !value.trim().is_empty()
            {
                urls.insert(key.to_owned(), value.trim().to_owned());
            }
        }
        urls
    }

    /// Problems with `services`: names must be lowercase words joined by `-`, and a `path` must
    /// stay inside the project and hold a blok.json.
    pub fn service_problems(&self, project_dir: &Path) -> Vec<String> {
        let mut problems = Vec::new();
        for (name, service) in &self.services {
            let well_named = !name.is_empty()
                && name.len() <= 24
                && name.starts_with(|c: char| c.is_ascii_lowercase())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !name.ends_with('-');
            if !well_named {
                problems.push(format!("services.{name}: a name is lowercase letters, digits and '-', starts with a letter, at most 24 characters"));
            }
            if let Some(path) = &service.path {
                let rel = Path::new(path);
                if rel.is_absolute()
                    || rel
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    problems.push(format!(
                        "services.{name}.path: \"{path}\" must be a folder inside the project"
                    ));
                } else if !project_dir.join(rel).join("blok.json").is_file() {
                    problems.push(format!(
                        "services.{name}.path: {path}/blok.json does not exist"
                    ));
                }
            } else if service.url.is_none() {
                problems.push(format!(
                    "services.{name}: give it a path (a service of this project) or a url"
                ));
            }
        }
        problems
    }

    pub fn load(project_dir: &Path) -> Result<Self, BlokError> {
        let path = project_dir.join("blok.json");
        let raw = std::fs::read_to_string(&path).map_err(|_| {
            BlokError::new(
                "project_config_missing",
                format!(
                    "No blok.json found in {}. Run `blokctl init` first.",
                    project_dir.display()
                ),
                "cli.project",
                ErrorCategory::Configuration,
            )
        })?;
        serde_json::from_str(&raw).map_err(|e| {
            BlokError::new(
                "invalid_project_config",
                format!("Invalid blok.json: {e}"),
                "cli.project",
                ErrorCategory::Configuration,
            )
        })
    }

    /// Writes `blok.json`. What did not change keeps its place and its bytes (BLOK-738).
    pub fn save(&self, project_dir: &Path) -> Result<(), BlokError> {
        let kept = std::fs::read_to_string(project_dir.join("blok.json"))
            .ok()
            .and_then(|old| self.written_into(&old));
        let content = match kept {
            Some(text) => text,
            None => serde_json::to_string_pretty(self)
                .map(|text| format!("{text}\n"))
                .map_err(|e| BlokError::unexpected(e.to_string(), "cli.project"))?,
        };
        crate::inside::write(project_dir, "blok.json", &content).map(drop)
    }

    /// `old`, a `blok.json`, with only what differs in `self` changed; `None` when it can't be told.
    fn written_into(&self, old: &str) -> Option<String> {
        let before = serde_json::from_str::<Self>(old).ok()?;
        let (before, after) = (
            serde_json::to_value(before).ok()?,
            serde_json::to_value(self).ok()?,
        );
        let mut doc = serde_json::from_str(old).ok()?;
        crate::json_merge::carry(&mut doc, &before, &after);
        let read = serde_json::from_value::<Self>(doc.clone()).ok()?;
        if serde_json::to_value(read).ok()? != after {
            return None;
        }
        crate::json_merge::merge(old, &doc.to_string()).ok()
    }
}

/// Loaded project node contracts, source contract paths, and workflows.
#[derive(Debug, Default)]
pub struct LoadedProject {
    pub contracts: BTreeMap<String, NodeContract>,
    pub contract_paths: BTreeMap<String, PathBuf>,
    pub workflows: Vec<(String, Workflow)>,
    /// Each workflow file, with the id of the workflow it holds.
    pub workflow_files: BTreeMap<PathBuf, String>,
    /// What read them, to read one again after an edit (`blokctl dev`).
    pub workflow_reader: WorkflowReader,
    /// The file each workflow was read from, by id.
    pub workflow_paths: BTreeMap<String, PathBuf>,
    /// `queries/**/*.sql` by name (`portal/sales` for `queries/portal/sales.sql`).
    pub queries: BTreeMap<String, String>,
    /// `templates/**/*` by path (`emails/welcome.html`).
    pub templates: BTreeMap<String, String>,
    /// Family interfaces by id: the core's, then the project's `interfaces/<family>/<verb>@N.json`.
    pub interfaces: BTreeMap<String, blok_domain::Interface>,
    /// What the host does not check in the schemas of contracts and workflows: keywords (`not`,
    /// `if`, ...; BLOK-141) and patterns that do not compile (BLOK-355), one line each, for
    /// `blokctl check` to warn about.
    pub unchecked_keywords: Vec<String>,
}

/// Loads all `nodes/**/*.contract.json`, `.blok/packages/**/contract.json`, and the workflows.
/// A contract's `"proof"` (ADR 0043) must name a known prover, a theorem and a spec in the node's
/// `proofs/` folder, and come with `"properties"`, which tie the proof's model to the handler.
fn check_proof(contract: &NodeContract, path: &Path) -> Result<(), BlokError> {
    let Some(proof) = &contract.proof else {
        return Ok(());
    };
    let mut problems = proof.problems();
    if contract.properties.is_empty() {
        problems.push(
            "a proved node also declares \"properties\", which tie the proof's model to the \
             handler (ADR 0043)"
                .to_owned(),
        );
    }
    if problems.is_empty() {
        return Ok(());
    }
    Err(BlokError::invalid_input(
        format!(
            "Invalid contract {}: proof: {}",
            path.display(),
            problems.join("; ")
        ),
        "cli.project",
    ))
}

pub fn load_project_units(project_dir: &Path) -> Result<LoadedProject, BlokError> {
    let mut loaded = LoadedProject::default();
    let mut contract_files = Vec::new();
    collect_files_with_suffix(
        &project_dir.join("nodes"),
        ".contract.json",
        &mut contract_files,
    )?;
    collect_files_with_suffix(
        &project_dir.join(".blok/packages"),
        "contract.json",
        &mut contract_files,
    )?;

    for path in contract_files {
        let raw = std::fs::read_to_string(&path).map_err(|e| cli_io("read contract", &e))?;
        let invalid = |e: serde_json::Error| {
            BlokError::invalid_input(
                format!("Invalid contract {}: {e}", path.display()),
                "cli.project",
            )
        };
        let mut doc: Value = serde_json::from_str(&raw).map_err(invalid)?;
        crate::contract_refs::resolve_refs(&mut doc, &path, project_dir)?;
        for side in ["input", "output", "writes"] {
            let found = crate::schema_notes::unchecked(&path, side, &doc[side]);
            loaded.unchecked_keywords.extend(found);
        }
        let contract: NodeContract = serde_json::from_value(doc).map_err(invalid)?;
        check_error_lists(&contract).map_err(|e| {
            BlokError::invalid_input(
                format!("Invalid contract {}: {e}", path.display()),
                "cli.project",
            )
        })?;
        blok_domain::validate_properties(&contract.properties).map_err(|e| {
            BlokError::invalid_input(
                format!("Invalid contract {}: {e}", path.display()),
                "cli.project",
            )
        })?;
        check_proof(&contract, &path)?;
        loaded.contract_paths.insert(contract.id.clone(), path);
        loaded.contracts.insert(contract.id.clone(), contract);
    }

    loaded.interfaces = load_interfaces(project_dir)?;
    check_access_rules(project_dir, &loaded.contracts)?;
    load_workflows(project_dir, &mut loaded)?;
    let found = crate::schema_notes::in_workflows(project_dir, &loaded);
    loaded.unchecked_keywords.extend(found);
    loaded.queries = load_queries(project_dir)?;
    loaded.templates = load_templates(project_dir)?;
    Ok(loaded)
}

/// blok.json's access rules, read on their own: a config that lacks something else still loads its
/// workflows (with no defaults), and must not lose its rules without a word. None without a file.
pub(crate) fn read_access_rules(
    project_dir: &Path,
) -> Result<BTreeMap<String, blok_domain::AccessRule>, BlokError> {
    #[derive(Deserialize)]
    struct Rules {
        #[serde(default)]
        access: BTreeMap<String, blok_domain::AccessRule>,
    }
    let path = project_dir.join("blok.json");
    if !path.exists() {
        return Ok(BTreeMap::new());
    }
    let raw = std::fs::read_to_string(&path).map_err(|e| cli_io("read blok.json", &e))?;
    let rules: Rules = serde_json::from_str(&raw).map_err(|e| {
        BlokError::new(
            CODE_ACCESS,
            format!("Invalid blok.json: {e}"),
            "cli.project",
            ErrorCategory::Configuration,
        )
    })?;
    Ok(rules.access)
}

/// Each access rule of blok.json is a node of the project that only reads, or a reason (ADR 0060).
fn check_access_rules(
    project_dir: &Path,
    contracts: &BTreeMap<String, NodeContract>,
) -> Result<(), BlokError> {
    let rules = read_access_rules(project_dir)?;
    if rules.is_empty() {
        return Ok(());
    }
    let contracts = with_system_contracts(contracts);
    let problems: Vec<String> = rules
        .iter()
        .filter_map(|(name, rule)| {
            let why = match rule.step() {
                Err(why) => why.to_owned(),
                Ok(None) => return None,
                Ok(Some(step)) => {
                    let why = contracts.get(&step.node).map_or_else(
                        || Some("is not a known node".to_owned()),
                        |c| blok_domain::unfit_access_rule(&blok_domain::NodeShape::from(c)),
                    )?;
                    format!("node \"{}\" {why}", step.node)
                }
            };
            Some(format!("blok.json access \"{name}\": {why}."))
        })
        .collect();
    if problems.is_empty() {
        return Ok(());
    }
    Err(BlokError::new(
        CODE_ACCESS,
        problems.join("\n"),
        "cli.project",
        ErrorCategory::Configuration,
    ))
}

/// The core's family interfaces, with the project's own `interfaces/**/*.json` on top.
pub(crate) fn load_interfaces(
    project_dir: &Path,
) -> Result<BTreeMap<String, blok_domain::Interface>, BlokError> {
    let mut all = blok_domain::builtin_interfaces();
    for (name, text) in load_named_files(&project_dir.join("interfaces"), ".json")? {
        let interface: blok_domain::Interface = serde_json::from_str(&text).map_err(|e| {
            BlokError::invalid_input(
                format!("Invalid interface interfaces/{name}.json: {e}"),
                "cli.project",
            )
        })?;
        all.insert(interface.id.clone(), interface);
    }
    Ok(all)
}

/// The lists that name a contract's errors name declared ones, and fit each other.
fn check_error_lists(contract: &NodeContract) -> Result<(), String> {
    check_error_inputs(contract)?;
    let unknown = contract
        .retryable
        .iter()
        .find(|c| !contract.declares_error(c));
    if let Some(code) = unknown {
        return Err(format!("retryable \"{code}\" is not one of its errors"));
    }
    check_nothing_done(contract)?;
    check_keeps_writes(contract)
}

/// A contract's `nothingDone` names its own `retryable` errors, never one that leaves open
/// whether the call acted, on a node that is not idempotent (such a node just acts again).
fn check_nothing_done(contract: &NodeContract) -> Result<(), String> {
    for code in &contract.nothing_done {
        if !contract.retryable.contains(code) {
            return Err(format!(
                "nothingDone \"{code}\" is not one of its retryable errors"
            ));
        }
        if ["timeout", "worker_lost"].contains(&code.as_str()) {
            return Err(format!(
                "nothingDone \"{code}\" cannot be: after it the call may have acted"
            ));
        }
    }
    if !contract.nothing_done.is_empty() && contract.idempotent {
        return Err("nothingDone is for a node that is not idempotent".to_owned());
    }
    Ok(())
}

/// A contract's `keepsWrites` names its own errors that are not `retryable` (a retry would write
/// again), on a node that writes the database.
fn check_keeps_writes(contract: &NodeContract) -> Result<(), String> {
    for code in &contract.keeps_writes {
        if !contract.declares_error(code) {
            return Err(format!("keepsWrites \"{code}\" is not one of its errors"));
        }
        if contract.retryable.contains(code) {
            return Err(format!(
                "keepsWrites \"{code}\" is also retryable, and each retry would write again"
            ));
        }
    }
    if !contract.keeps_writes.is_empty() && !contract.effects.iter().any(|e| e == "db") {
        return Err("keepsWrites needs the effect \"db\"".to_owned());
    }
    Ok(())
}

/// A contract's `errorInputs` names its own errors and inputs.
fn check_error_inputs(contract: &NodeContract) -> Result<(), String> {
    let accepted = contract.input.properties.as_ref();
    for (code, inputs) in &contract.error_inputs {
        if !contract.declares_error(code) {
            return Err(format!("errorInputs \"{code}\" is not one of its errors"));
        }
        if let Some(input) = inputs
            .iter()
            .map(|cause| {
                cause
                    .split_once('=')
                    .map_or(cause.as_str(), |(input, _)| input)
            })
            .find(|i| accepted.is_some_and(|p| !p.contains_key(*i)))
        {
            return Err(format!(
                "errorInputs \"{code}\" names input \"{input}\", which its input does not have"
            ));
        }
    }
    Ok(())
}

/// `queries/**/*.sql` by name (`portal/sales` for `queries/portal/sales.sql`).
pub fn load_queries(project_dir: &Path) -> Result<BTreeMap<String, String>, BlokError> {
    load_named_files(&project_dir.join("queries"), ".sql")
}

/// The templates (`templates/**/*`) by path.
pub(crate) fn load_templates(project_dir: &Path) -> Result<BTreeMap<String, String>, BlokError> {
    load_named_files(&project_dir.join("templates"), "")
}

/// The files under `root` ending in `suffix`, by path without that suffix:
/// `queries/portal/sales.sql` is `portal/sales`, `templates/emails/welcome.html` is
/// `emails/welcome.html`.
fn load_named_files(root: &Path, suffix: &str) -> Result<BTreeMap<String, String>, BlokError> {
    let mut files = Vec::new();
    collect_files_with_suffix(root, suffix, &mut files)?;
    let mut named = BTreeMap::new();
    for path in files {
        let text = std::fs::read_to_string(&path).map_err(|e| cli_io("read named file", &e))?;
        let rel = path.strip_prefix(root).unwrap_or(&path);
        let parts: Vec<String> = rel
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let name = parts.join("/");
        named.insert(name.strip_suffix(suffix).unwrap_or(&name).to_owned(), text);
    }
    Ok(named)
}

/// Loads `workflows/**/*.json`, and the `#[workflow]` of each `workflows/**/*.rs`, read without
/// compiling (ADR 0023): its node paths name the project's nodes, `shop::create_order` for
/// `shop/create-order@1`.
fn load_workflows(project_dir: &Path, loaded: &mut LoadedProject) -> Result<(), BlokError> {
    let mut reader = WorkflowReader::new(project_dir, loaded.contracts.keys());
    let mut pending = workflow_files(project_dir)?;
    let mut refused: Vec<String> = Vec::new();
    // A workflow file that names one not loaded yet waits for the next round; a round that
    // loads nothing leaves only real errors (an unknown path, or workflows that name each other).
    loop {
        let mut waiting = Vec::new();
        let mut errors: Vec<BlokError> = Vec::new();
        let before = loaded.workflows.len();
        for path in pending {
            let (id, wf) = match reader.read(&path) {
                Ok(Some(found)) => found,
                Ok(None) => continue,
                // Every route without a rule is named at once, not one per run.
                Err(err) if err.code == CODE_ACCESS => {
                    refused.push(err.message);
                    continue;
                }
                Err(err) if path.extension().is_none_or(|e| e != "json") => {
                    errors.push(err);
                    waiting.push(path);
                    continue;
                }
                Err(err) => return Err(err),
            };
            if loaded.workflows.iter().any(|(taken, _)| *taken == id) {
                let message = format!("{}: another workflow file is {id}", path.display());
                return Err(BlokError::invalid_input(message, "cli.project"));
            }
            reader.add_workflow(&id);
            loaded.workflow_paths.insert(id.clone(), path.clone());
            loaded.workflow_files.insert(path, id.clone());
            loaded.workflows.push((id, wf));
        }
        if errors.is_empty() || loaded.workflows.len() == before {
            loaded.workflow_reader = reader;
            if errors.is_empty() && refused.is_empty() {
                return Ok(());
            }
            let message = errors
                .iter()
                .map(|e| e.message.as_str())
                .chain(refused.iter().map(String::as_str))
                .collect::<Vec<_>>();
            return Err(BlokError::invalid_input(message.join("\n"), "cli.project"));
        }
        pending = waiting;
    }
}

/// Every workflow file: `workflows/**/*.json`, then `*.rs`, then `*.ts` (JSON first: a
/// TypeScript or Rust workflow can name any loaded workflow as a step,
/// `workflows.billing.charge`, `workflows::billing::charge`; ADR 0035). A `<name>.test.json`
/// beside a workflow is its HTTP test file (`blokctl test`), not a workflow.
fn workflow_files(project_dir: &Path) -> Result<Vec<PathBuf>, BlokError> {
    let wf_root = project_dir.join("workflows");
    let mut wf_files = Vec::new();
    for suffix in [".json", ".rs", ".ts"] {
        collect_files_with_suffix(&wf_root, suffix, &mut wf_files)?;
    }
    wf_files.retain(|path| !is_workflow_test_file(path));
    Ok(wf_files)
}

/// Whether `path` is a workflow's HTTP test file (`<name>.test.json`) or its evaluation
/// (`<name>.eval.json`), not a workflow.
pub(crate) fn is_workflow_test_file(path: &Path) -> bool {
    let path = path.to_string_lossy();
    path.ends_with(".test.json") || path.ends_with(crate::eval::EVAL_SUFFIX)
}

/// A route whose access rule is missing or does not run (ADR 0060).
const CODE_ACCESS: &str = "access_rule";

/// Reads one workflow file with what `blok.json` adds to it (providers, default headers and
/// HTTP errors, shared page props), as [`load_project_units`] does for each.
#[derive(Debug, Clone, Default)]
pub struct WorkflowReader {
    project_dir: PathBuf,
    /// A node's (or a loaded workflow's) Rust path (`shop::create_order`) and TypeScript path
    /// (`shop.createOrder`), to its id.
    node_paths: BTreeMap<String, String>,
    defaults: ProjectDefaultsConfig,
    rate_limits: BTreeMap<String, blok_domain::NamedLimit>,
    shared: BTreeMap<String, String>,
    providers: BTreeMap<String, String>,
    mcp: blok_domain::McpServerConfig,
    access: BTreeMap<String, blok_domain::AccessRule>,
    /// Why blok.json's access rules do not read, when they are there and do not: no workflow loads
    /// without knowing them.
    unread_access: Option<BlokError>,
    /// The file of each workflow it read, by workflow id.
    sources: WorkflowSources,
}

impl WorkflowReader {
    /// A reader for the project's workflows, whose nodes are `contract_ids` and the system's.
    pub fn new<'a>(project_dir: &Path, contract_ids: impl Iterator<Item = &'a String>) -> Self {
        let config = BlokProjectConfig::load(project_dir).ok();
        let (defaults, rate_limits, shared, providers, mcp) = config
            .map(|p| {
                (
                    p.defaults,
                    p.rate_limits,
                    p.inertia.share,
                    p.providers,
                    p.mcp,
                )
            })
            .unwrap_or_default();
        let (access, unread_access) = match read_access_rules(project_dir) {
            Ok(rules) => (rules, None),
            Err(err) => (BTreeMap::new(), Some(err)),
        };
        // A node's Rust path and TypeScript path never collide. shortcut: two ids with the same
        // path (`a/b-c@1`, `a/b_c@1`): the later one wins.
        let node_paths = contract_ids
            .cloned()
            .chain(blok_engine::system_contracts().into_iter().map(|c| c.id))
            .flat_map(|id| {
                let paths = [blok_lower::rust_path(&id), blok_lower::ts_path(&id)];
                paths.map(|path| (path, id.clone()))
            })
            .collect();
        Self {
            project_dir: project_dir.to_path_buf(),
            node_paths,
            defaults,
            rate_limits,
            shared,
            providers,
            mcp,
            access,
            unread_access,
            sources: WorkflowSources::new(),
        }
    }

    /// Lets a TypeScript or Rust workflow name the workflow `id` as a step (ADR 0035); a node
    /// with the same path keeps it.
    pub fn add_workflow(&mut self, id: &str) {
        for handle in [blok_lower::rust_path(id), blok_lower::ts_path(id)] {
            self.node_paths
                .entry(handle)
                .or_insert_with(|| id.to_owned());
        }
    }

    /// The workflow in `path` and its id; `None` for a `.ts` or `.rs` file that holds none.
    pub fn read(&mut self, path: &Path) -> Result<Option<(String, Workflow)>, BlokError> {
        let raw = std::fs::read_to_string(path).map_err(|e| cli_io("read workflow", &e))?;
        self.read_text(path, &raw)
    }

    /// The workflow `raw` is as the file at `path`.
    pub fn read_text(
        &mut self,
        path: &Path,
        raw: &str,
    ) -> Result<Option<(String, Workflow)>, BlokError> {
        let Some((given_id, mut wf, lines)) =
            read_workflow(path, raw, &self.node_paths, &self.project_dir)?
        else {
            return Ok(None);
        };
        if let Some(err) = &self.unread_access {
            return Err(err.clone());
        }
        self.apply_defaults(&mut wf);
        if let Some(tool) = wf.trigger.as_mut().and_then(|t| t.mcp.as_mut()) {
            self.mcp.lend_auth(tool).map_err(|why| {
                BlokError::new(
                    "invalid_mcp_trigger",
                    format!("{}: {why}", path.display()),
                    "cli.project",
                    ErrorCategory::Configuration,
                )
            })?;
        }
        let own = wf.steps.len();
        blok_domain::apply_access(&mut wf, &self.access).map_err(|why| {
            let message = format!("{}: {why}", path.display());
            BlokError::new(
                CODE_ACCESS,
                message,
                "cli.project",
                ErrorCategory::Configuration,
            )
        })?;
        blok_domain::resolve_providers(&mut wf, &self.providers);
        let wf_root = self.project_dir.join("workflows");
        let id =
            given_id.unwrap_or_else(|| workflow_id(&workflow_key_from_path(&wf_root, path), &wf));
        let added = wf.steps.len() - own;
        let source = self.source(path, raw, lines, added);
        self.sources.insert(id.clone(), source);
        Ok(Some((id, wf)))
    }

    /// The file of each workflow read so far, by workflow id: one removed since may still be here.
    pub const fn sources(&self) -> &WorkflowSources {
        &self.sources
    }

    fn source(
        &self,
        path: &Path,
        raw: &str,
        lines: blok_lower::Lines,
        added: usize,
    ) -> WorkflowSource {
        let file = path.strip_prefix(&self.project_dir).unwrap_or(path);
        let parts: Vec<_> = file.iter().map(std::ffi::OsStr::to_string_lossy).collect();
        WorkflowSource {
            file: parts.join("/"),
            language: match path.extension().and_then(|e| e.to_str()) {
                Some("rs") => "rust",
                Some("ts") => "typescript",
                _ => "json",
            },
            hash: crate::commands::migrate::checksum(raw),
            lines,
            added,
        }
    }

    /// blok.json `defaults` (http errors, response headers) and the Inertia shared props.
    fn apply_defaults(&self, wf: &mut Workflow) {
        if wf.timeout.is_none() {
            wf.timeout.clone_from(&self.defaults.timeout);
        }
        if let Some(http) = wf.trigger.as_mut().and_then(|t| t.http.as_mut()) {
            for (code, status) in &self.defaults.http_errors {
                http.errors.entry(code.clone()).or_insert(*status);
            }
            let counted = |(_, path)| blok_domain::limit_for(&self.rate_limits, path).is_some();
            let named_limit = http.routes().all(counted);
            http.named_limit = named_limit;
            let base = blok_domain::error_body_for(&self.defaults.error_body, &http.path);
            http.error_body = match (http.error_body.take(), base) {
                (Some(own), Some(base)) => Some(own.over(base)),
                (own, base) => own.or(base),
            };
            http.cors = http
                .cors
                .take()
                .or_else(|| blok_domain::cors_for(&self.defaults.cors, &http.path));
            if let (Some(form), Some(base)) = (&mut http.form, &self.defaults.form) {
                form.wear(base);
            }
            if !self.defaults.response.is_empty() {
                let own = &mut wf.response.get_or_insert_default().headers;
                for (name, value) in &self.defaults.response.headers {
                    if !own.keys().any(|k| k.eq_ignore_ascii_case(name)) {
                        own.insert(name.clone(), value.clone());
                    }
                }
            }
        }
        if let Some(response) = wf.response.as_mut().filter(|r| r.page.is_some()) {
            for (name, template) in &self.shared {
                response
                    .share
                    .entry(name.clone())
                    .or_insert_with(|| template.clone());
            }
        }
    }
}

/// Resolves the `$ref`s in a workflow file's schemas: a route's `query` and `body`, a tool's `body`, its own `input` and every
/// step's `output`.
pub(crate) fn resolve_schema_refs(
    doc: &mut Value,
    path: &Path,
    project_dir: &Path,
) -> Result<(), BlokError> {
    resolve_output_refs(doc, path, project_dir)?;
    for part in [
        "/trigger/http/query",
        "/trigger/http/body",
        "/trigger/mcp/body",
        "/input",
    ] {
        if let Some(schema) = doc.pointer_mut(part) {
            crate::contract_refs::resolve_refs(schema, path, project_dir)?;
        }
    }
    Ok(())
}

/// Resolves the `$ref`s in every step's `output` schema, as in a contract; nowhere else, since
/// inputs are data and may hold a `$ref` key of their own.
fn resolve_output_refs(doc: &mut Value, path: &Path, project_dir: &Path) -> Result<(), BlokError> {
    match doc {
        Value::Object(map) => {
            for (key, value) in map.iter_mut() {
                if key == "output" && value.is_object() {
                    crate::contract_refs::resolve_refs(value, path, project_dir)?;
                } else if key != "inputs" {
                    resolve_output_refs(value, path, project_dir)?;
                }
            }
            Ok(())
        }
        Value::Array(items) => items
            .iter_mut()
            .try_for_each(|v| resolve_output_refs(v, path, project_dir)),
        _ => Ok(()),
    }
}

/// A workflow file's workflow and its `id` option: JSON, the `#[workflow]` of a `.rs` file, or
/// the `export default workflow(..)` of a `.ts` file; `None` for a `.rs` or `.ts` file without
/// one, such as a module of shared types.
fn read_workflow(
    path: &Path,
    raw: &str,
    node_paths: &BTreeMap<String, String>,
    project_dir: &Path,
) -> Result<Option<(Option<String>, Workflow, blok_lower::Lines)>, BlokError> {
    let invalid =
        |at: String| BlokError::invalid_input(format!("{}:{at}", path.display()), "cli.project");
    let lowered = match path.extension().and_then(|e| e.to_str()) {
        Some("rs") => rust_workflow(raw, node_paths).map_err(invalid)?,
        Some("ts") => {
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("workflow");
            blok_lower::typescript(raw, name, &|ts| node_paths.get(ts).cloned()).map_err(invalid)?
        }
        _ => {
            let bad = |e: serde_json::Error| {
                BlokError::invalid_input(
                    format!("Invalid workflow {}: {e}", path.display()),
                    "cli.project",
                )
            };
            let mut doc: Value = serde_json::from_str(raw).map_err(bad)?;
            known_keys(&doc, path)?;
            resolve_schema_refs(&mut doc, path, project_dir)?;
            let wf = serde_json::from_value(doc).map_err(bad)?;
            return Ok(Some((None, wf, crate::json_lines::of(raw))));
        }
    };
    let Some(lowered) = lowered else {
        return Ok(None);
    };
    known_keys(&lowered.ir, path)?;
    let wf = serde_json::from_value(lowered.ir).map_err(|e| invalid(format!(" {e}")))?;
    Ok(Some((lowered.id, wf, lowered.lines)))
}

/// Refuses a workflow with keys BLOK does not read: one misspelled (`ratelimit`) would otherwise
/// be the same as one left out (BLOK-413). Runs already stored are never read through here.
fn known_keys(doc: &Value, path: &Path) -> Result<(), BlokError> {
    let unknown = blok_domain::unknown_keys(doc);
    if unknown.is_empty() {
        return Ok(());
    }
    let list: Vec<String> = unknown.iter().map(|key| format!("\n  - {key}")).collect();
    Err(BlokError::new(
        "unknown_workflow_key",
        format!("Invalid workflow {}:{}", path.display(), list.concat()),
        "cli.project",
        ErrorCategory::Configuration,
    ))
}

/// The one `#[workflow]` of a Rust workflow file, its node paths read as node ids. An error is
/// `line:column: message`, as for TypeScript.
fn rust_workflow(
    source: &str,
    node_paths: &BTreeMap<String, String>,
) -> Result<Option<blok_lower::Workflow>, String> {
    let mut found = blok_lower::file(source).map_err(|e| blok_lower::located(&e))?;
    if let Some(second) = found.get(1) {
        let name = &second.fn_name;
        return Err(format!(
            " one #[workflow] per file: move `{name}` to its own file"
        ));
    }
    let Some(mut lowered) = found.pop() else {
        return Ok(None);
    };
    lowered
        .resolve(|rust| node_paths.get(rust).cloned())
        .map_err(|e| blok_lower::located(&e))?;
    Ok(Some(lowered))
}

/// The project's contracts and the engine's own nodes (`run/signal@1`, `queue/enqueue@1`, …),
/// which every project can use; a project contract with the same id wins.
pub fn with_system_contracts(
    contracts: &BTreeMap<String, NodeContract>,
) -> BTreeMap<String, NodeContract> {
    let mut all = contracts.clone();
    for contract in blok_engine::system_contracts() {
        all.entry(contract.id.clone()).or_insert(contract);
    }
    all
}

/// The generated schema of a workflow's `response`: headers, cookies, the Inertia page and the
/// redirect besides its `result`.
/// The v1 workflow schema with a step's `node` narrowed to this project's node and workflow ids.
/// It carries no `$id` (it is not the published schema) and names the one it is built from.
pub fn project_workflow_schema(node_ids: Vec<Value>) -> Value {
    let mut schema = blok_domain::schemas::workflow_v1();
    let published = schema["$id"].clone();
    if let Some(doc) = schema.as_object_mut() {
        doc.remove("$id");
        doc.insert(
            "title".to_owned(),
            json!("BLOK workflow, schema v1, with this project's nodes"),
        );
        doc.insert(
            "$comment".to_owned(),
            json!(format!(
                "Written by blokctl from {} and this project's node ids; do not edit.",
                published.as_str().unwrap_or("the v1 workflow schema")
            )),
        );
    }
    if let Some(node) = schema.pointer_mut("/$defs/step/properties/node") {
        node["enum"] = Value::Array(node_ids);
    }
    schema
}

/// Generates a zero-Java JSON Schema (`project-workflow.schema.json`) listing every loaded node id,
/// and `workflow.d.ts`, the types a TypeScript workflow imports.
pub fn write_dynamic_workflow_schema(
    project_dir: &Path,
    contracts: &BTreeMap<String, NodeContract>,
) -> Result<PathBuf, BlokError> {
    let contracts = &with_system_contracts(contracts);
    // A step may also call a workflow of the project (ADR 0035).
    let workflows = load_project_units(project_dir)
        .map(|loaded| loaded.workflows)
        .unwrap_or_default();
    // A step may name a family interface the project provides, by blok.json `providers` or a
    // node's `implements` (ADR 0045); `blokctl check` says when one still needs a provider.
    let providers = BlokProjectConfig::load(project_dir)
        .map(|p| p.providers)
        .unwrap_or_default();
    let interfaces: std::collections::BTreeSet<&String> = providers
        .keys()
        .chain(contracts.values().filter_map(|c| c.implements.as_ref()))
        .filter(|id| !contracts.contains_key(*id))
        .collect();
    let node_ids: Vec<Value> = contracts
        .keys()
        .chain(workflows.iter().map(|(id, _)| id))
        .chain(interfaces)
        .map(|id| Value::String(id.clone()))
        .collect();
    let schema = project_workflow_schema(node_ids);
    let text = serde_json::to_string_pretty(&schema)
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.schema"))?;
    let out_path = crate::inside::write(
        project_dir,
        ".blok/project-workflow.schema.json",
        &format!("{text}\n"),
    )?;
    // `dashboards/<name>.json` names it in `$schema` (Studio's dashboards, CLOUD-12).
    let dashboard = serde_json::to_string_pretty(&blok_domain::schemas::dashboard_v1())
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.schema"))?;
    crate::inside::write(
        project_dir,
        ".blok/dashboard.schema.json",
        &format!("{dashboard}\n"),
    )?;
    crate::workflow_types::write_workflow_types(project_dir, contracts)?;
    crate::node_types::write_node_types(project_dir, contracts)?;
    Ok(out_path)
}

/// Stored managed connections file at `.blok/connections.secret.json` (`S10`, gitignored).
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ConnectionSecretsFile {
    #[serde(default)]
    pub connections: BTreeMap<String, StoredConnection>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredConnection {
    pub provider: String,
    pub fields: BTreeMap<String, String>,
}

/// The user's home folder, where sealed connections keep their key (`~/.blok/keys/`).
pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

fn secrets_key(project_dir: &Path) -> Result<Option<[u8; 32]>, BlokError> {
    let env = |name: &str| std::env::var(name).ok();
    crate::sealed::find_key(project_dir, &env, home_dir().as_deref())
}

/// A connection's field as text, which is all a node reads (BLOK-306): a number or a boolean as
/// JSON writes it, none for null. A list or an object is refused by name, without its value.
pub(crate) fn connection_field(
    source: &str,
    alias: &str,
    field: &str,
    value: &Value,
) -> Result<Option<String>, BlokError> {
    match value {
        Value::String(text) => Ok(Some(text.clone())),
        Value::Number(_) | Value::Bool(_) => Ok(Some(value.to_string())),
        Value::Null => Ok(None),
        Value::Array(_) | Value::Object(_) => Err(BlokError::new(
            "invalid_connection_field",
            format!(
                "{source}: field \"{field}\" of connection \"{alias}\" is a list or an object. A connection's fields are text: write it as a JSON string."
            ),
            "cli.conn",
            blok_domain::ErrorCategory::Configuration,
        )),
    }
}

/// Turns every field of a connections file into the text [`connection_field`] says.
fn texts_only(file: &mut Value) -> Result<(), BlokError> {
    let connections = file.get_mut("connections").and_then(Value::as_object_mut);
    for (alias, connection) in connections.into_iter().flatten() {
        let Some(fields) = connection.get_mut("fields").and_then(Value::as_object_mut) else {
            continue;
        };
        for (field, value) in std::mem::take(fields) {
            let text = connection_field("connections.secret.json", alias, &field, &value)?;
            fields.extend(text.map(|text| (field, Value::String(text))));
        }
    }
    Ok(())
}

impl ConnectionSecretsFile {
    pub fn load_or_default(project_dir: &Path) -> Result<Self, BlokError> {
        Ok(Self::load_sealed(project_dir)?.0)
    }

    /// The file and whether it is sealed on disk (BLOK-7); a sealed file needs its key.
    pub fn load_sealed(project_dir: &Path) -> Result<(Self, bool), BlokError> {
        let path = project_dir.join(".blok/connections.secret.json");
        if !path.exists() {
            return Ok((Self::default(), false));
        }
        let invalid = |e: serde_json::Error| {
            BlokError::invalid_input(format!("Invalid connections.secret.json: {e}"), "cli.conn")
        };
        let raw = std::fs::read_to_string(&path).map_err(|e| cli_io("read connections", &e))?;
        let mut value: Value = serde_json::from_str(&raw).map_err(invalid)?;
        let sealed = crate::sealed::is_sealed(&value);
        if sealed {
            let plain = crate::sealed::open(&value, secrets_key(project_dir)?.as_ref())?;
            value = serde_json::from_str(&plain).map_err(invalid)?;
        }
        texts_only(&mut value)?;
        serde_json::from_value(value)
            .map(|f| (f, sealed))
            .map_err(invalid)
    }

    /// Writes the file, sealed when a key is set (`BLOK_SECRETS_KEY` or the project's key file).
    pub fn save(&self, project_dir: &Path) -> Result<PathBuf, BlokError> {
        let key = secrets_key(project_dir)?;
        self.save_with(project_dir, key.as_ref())
    }

    /// Writes the file, sealed under `key`, or plain without one.
    pub fn save_with(
        &self,
        project_dir: &Path,
        key: Option<&[u8; 32]>,
    ) -> Result<PathBuf, BlokError> {
        let dir = project_dir.join(".blok");
        std::fs::create_dir_all(&dir).map_err(|e| cli_io("mkdir .blok", &e))?;
        let path = dir.join("connections.secret.json");
        let mut text = serde_json::to_string_pretty(self)
            .map_err(|e| BlokError::unexpected(e.to_string(), "cli.conn"))?;
        if let Some(key) = key {
            text = crate::sealed::seal(&text, key)?;
        }
        std::fs::write(&path, format!("{text}\n")).map_err(|e| cli_io("write connections", &e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(path)
    }
}

/// Shared DRY file writer creating parent directories and recording the relative path written.
pub(crate) fn write_project_file(
    root: &Path,
    rel: &str,
    content: &str,
    written: &mut Vec<String>,
) -> Result<(), BlokError> {
    crate::inside::write(root, rel, content)?;
    written.push(rel.to_owned());
    Ok(())
}

/// Lowercase ASCII alphanumeric slug with `-` separators (shared across scaffold & deploy).
pub(crate) fn sanitize_slug(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_owned()
}

pub(crate) fn collect_files_with_suffix(
    dir: &Path,
    suffix: &str,
    out: &mut Vec<PathBuf>,
) -> Result<(), BlokError> {
    if !dir.exists() {
        return Ok(());
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| cli_io("read_dir", &e))?
        .filter_map(|e| e.ok().map(|entry| entry.path()))
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            collect_files_with_suffix(&path, suffix, out)?;
        } else if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(suffix))
        {
            out.push(path);
        }
    }
    Ok(())
}

/// Derives a collision-free canonical workflow key from its relative path under `workflows/`.
///
/// Supports flat (`workflows/hello.json`), versioned (`workflows/v1/hello/hello.json`), and
/// domain-grouped (`workflows/v1/issues/create/create.json` or `workflows/v1/issues/create.json`):
/// - Strips a leading `v<N>` version folder (version lives in `@<major>`)
/// - Deduplicates `<name>/<name>.json` -> `<name>`
pub(crate) fn workflow_key_from_path(workflows_root: &Path, file_path: &Path) -> String {
    let rel = file_path.strip_prefix(workflows_root).unwrap_or(file_path);
    let mut parts: Vec<String> = rel
        .components()
        .filter_map(|c| c.as_os_str().to_str().map(ToOwned::to_owned))
        .collect();
    if let Some(last) = parts.last_mut()
        && let Some(stripped) = [".json", ".rs", ".ts"]
            .iter()
            .find_map(|suffix| last.strip_suffix(suffix))
    {
        *last = stripped.to_owned();
    }
    if parts.len() > 1 && is_version_segment(&parts[0]) {
        parts.remove(0);
    }
    if parts.len() >= 2 && parts[parts.len() - 1] == parts[parts.len() - 2] {
        parts.pop();
    }
    if parts.is_empty() {
        "workflow".to_owned()
    } else {
        parts.join("/")
    }
}

fn is_version_segment(seg: &str) -> bool {
    seg.strip_prefix('v')
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

pub(crate) fn cli_io(op: &str, err: &std::io::Error) -> BlokError {
    BlokError::new(
        "cli_io_error",
        format!("CLI I/O error during {op}: {err}"),
        "cli",
        ErrorCategory::Internal,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_writes_names_final_errors_of_a_node_that_writes() {
        let any = blok_domain::JsonSchema::any;
        let mut contract = NodeContract::new("auth/check@1", any(), any());
        contract.errors = vec!["wrong".into(), "down".into()];
        contract.retryable = vec!["down".into()];
        contract.effects = vec!["db".into()];
        for (codes, why) in [
            (vec!["wrong"], None),
            (vec!["other"], Some("not one of its errors")),
            (vec!["down"], Some("also retryable")),
        ] {
            contract.keeps_writes = codes.into_iter().map(str::to_owned).collect();
            let found = super::check_error_lists(&contract).err();
            assert_eq!(found.is_some(), why.is_some(), "{found:?}");
            assert!(found.unwrap_or_default().contains(why.unwrap_or_default()));
        }
        contract.keeps_writes = vec!["wrong".into()];
        contract.effects = vec!["db.read".into()];
        assert!(super::check_error_lists(&contract).is_err());
    }

    #[test]
    fn nothing_done_names_retryable_errors_that_leave_no_doubt() {
        let any = blok_domain::JsonSchema::any;
        let mut contract = NodeContract::new("chat/send@1", any(), any());
        contract.errors = vec!["rate_limited".into(), "refused".into(), "timeout".into()];
        contract.retryable = vec!["rate_limited".into(), "timeout".into()];
        for (code, why) in [
            ("rate_limited", None),
            ("refused", Some("not one of its retryable errors")),
            ("other", Some("not one of its retryable errors")),
            ("timeout", Some("may have acted")),
        ] {
            contract.nothing_done = vec![code.to_owned()];
            let found = super::check_error_lists(&contract).err();
            assert_eq!(found.is_some(), why.is_some(), "{found:?}");
            assert!(found.unwrap_or_default().contains(why.unwrap_or_default()));
        }
        contract.nothing_done = vec!["rate_limited".into()];
        contract.idempotent = true;
        assert!(super::check_error_lists(&contract).is_err());
    }

    #[test]
    fn a_retryable_code_must_be_one_of_the_contract_errors() {
        let dir = std::env::temp_dir().join(format!("blok-retryable-{}", std::process::id()));
        let node = dir.join("nodes/v1/pay");
        std::fs::create_dir_all(&node).unwrap();
        let contract = |retryable: &str| {
            format!(
                r#"{{"id":"pay/charge@1","input":{{"type":"object"}},"output":{{"type":"object"}},
                "errors":["pay_unreachable"],"retryable":[{retryable}]}}"#
            )
        };
        let file = node.join("pay.contract.json");
        std::fs::write(&file, contract(r#""pay_unreachable""#)).unwrap();
        let loaded = load_project_units(&dir).unwrap();
        assert_eq!(
            loaded.contracts["pay/charge@1"].retryable,
            ["pay_unreachable"]
        );
        std::fs::write(&file, contract(r#""pay_down""#)).unwrap();
        let err = load_project_units(&dir).unwrap_err();
        assert!(
            err.message
                .contains(r#"retryable "pay_down" is not one of its errors"#),
            "{err}"
        );
    }

    #[test]
    fn a_step_output_may_ref_a_project_schema_and_inputs_keep_their_ref_keys() {
        let dir = std::env::temp_dir().join(format!("blok-wf-ref-{}", std::process::id()));
        let wf_dir = dir.join("workflows/v1/shop");
        std::fs::create_dir_all(&wf_dir).unwrap();
        std::fs::create_dir_all(dir.join("schemas")).unwrap();
        std::fs::write(
            dir.join("schemas/sale.json"),
            r#"{"type":"object","properties":{"id":{"type":"string"}}}"#,
        )
        .unwrap();
        let wf = |target: &str| {
            format!(
                r#"{{"name":"shop","version":"1.0.0","steps":[{{"name":"s","node":"db/query@1",
                "inputs":{{"query":"shop/sale","params":{{"output":{{"$ref":"kept"}}}}}},
                "output":{{"type":"object","properties":{{"rows":{{"type":"array","items":{{"$ref":"{target}"}}}}}}}}}}]}}"#
            )
        };
        let file = wf_dir.join("shop.json");
        std::fs::write(&file, wf("../../../schemas/sale.json")).unwrap();
        let loaded = load_project_units(&dir).unwrap();
        let blok_domain::Entry::Step(step) = &loaded.workflows[0].1.steps[0] else {
            panic!("not a step");
        };
        let rows = &step.output.as_ref().unwrap().properties.as_ref().unwrap()["rows"];
        let sale = rows.items.as_ref().unwrap();
        assert!(
            sale.properties.as_ref().unwrap().contains_key("id"),
            "{sale:?}"
        );
        let params = step.inputs.iter().find(|(k, _)| *k == "params").unwrap().1;
        assert_eq!(params["output"]["$ref"], "kept");
        std::fs::write(&file, wf("../../../schemas/gone.json")).unwrap();
        let err = load_project_units(&dir).unwrap_err();
        assert!(err.message.contains("gone.json"), "{err}");
    }

    #[test]
    fn blok_json_inertia_share_reaches_every_page_and_only_pages() {
        let dir = std::env::temp_dir().join(format!("blok-share-{}", std::process::id()));
        for (name, response) in [
            ("show", r#"{"page":"Orders/Show","share":{"app":"Mine"}}"#),
            ("api", r#"{"headers":{"x-a":"1"}}"#),
        ] {
            let wf_dir = dir.join(format!("workflows/v1/{name}"));
            std::fs::create_dir_all(&wf_dir).unwrap();
            let wf = format!(
                r#"{{"name":"{name}","version":"1.0.0","trigger":{{"http":{{"method":"GET","path":"/{name}"}}}},
                "steps":[{{"name":"m","node":"data/map@1","inputs":{{"a":1}}}}],"result":"${{m}}","response":{response}}}"#
            );
            std::fs::write(wf_dir.join(format!("{name}.json")), wf).unwrap();
        }
        std::fs::write(
            dir.join("blok.json"),
            r#"{"name":"shop","version":"1.0.0","inertia":{"share":{"app":"Loja","year":"2026"}}}"#,
        )
        .unwrap();
        let loaded = load_project_units(&dir).unwrap();
        let share = |name: &str| {
            let (_, wf) = loaded
                .workflows
                .iter()
                .find(|(_, w)| w.name == name)
                .unwrap();
            wf.response.as_ref().unwrap().share.clone()
        };
        let page = share("show");
        assert_eq!(page["app"], "Mine");
        assert_eq!(page["year"], "2026");
        assert!(share("api").is_empty());
    }

    #[test]
    fn a_change_to_blok_json_leaves_the_rest_as_it_is_written() {
        let dir = std::env::temp_dir().join(format!("blok-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let written = r#"{
  "version": "1.0.0",
  "name": "shop",
  "x-ours": { "b": 1, "a": 2 },
  "redact": [ "taxId", "iban" ],
  "runtimes": {
    "enabled": {
      "runtime.nodejs": {}
    }
  }
}
"#;
        std::fs::write(dir.join("blok.json"), written).unwrap();
        let read = || std::fs::read_to_string(dir.join("blok.json")).unwrap();
        let mut project = BlokProjectConfig::load(&dir).unwrap();
        project.save(&dir).unwrap();
        assert_eq!(read(), written, "nothing changed");

        project.runtimes.enabled.insert(
            "runtime.bun".to_owned(),
            blok_domain::EnabledRuntimeConfig::default(),
        );
        project.save(&dir).unwrap();
        let lines = |text: &str| text.lines().map(str::to_owned).collect::<Vec<_>>();
        let (old, new) = (lines(written), lines(&read()));
        let kept = |line: &&String| !new.contains(line);
        let gone: Vec<_> = old.iter().filter(kept).collect();
        assert!(gone.len() <= 1, "{}", read());
        let again = BlokProjectConfig::load(&dir).unwrap();
        assert_eq!(again.runtimes.enabled.len(), 2, "{}", read());

        project.runtimes.enabled.remove("runtime.bun");
        project.save(&dir).unwrap();
        assert_eq!(read(), written, "taken back");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn redact_names_in_blok_json_add_to_the_default_list() {
        let project: BlokProjectConfig =
            serde_json::from_str(r#"{"name":"demo","version":"0.1.0","redact":["iban","taxId"]}"#)
                .unwrap();
        let redactor = blok_engine::Redactor::new(&project.redact);
        assert!(redactor.hides("IBAN") && redactor.hides("tax_id") && redactor.hides("password"));
        assert!(!redactor.hides("email"));
        let old: BlokProjectConfig =
            serde_json::from_str(r#"{"name":"demo","version":"0.1.0"}"#).unwrap();
        assert_eq!(old.redact, Vec::<String>::new());
        assert!(!serde_json::to_string(&old).unwrap().contains("redact"));
    }

    #[test]
    fn workflow_env_keeps_only_blok_public_and_declared_names() {
        let project: BlokProjectConfig =
            serde_json::from_str(r#"{"name":"demo","version":"0.1.0","env":["REGION"]}"#).unwrap();
        let vars = [
            ("REGION", "eu"),
            ("BLOK_PUBLIC_APP_URL", "https://app.example"),
            ("DATABASE_URL", "postgres://user:pass@db/prod"),
            ("AWS_SECRET_ACCESS_KEY", "never"),
            ("BLOK_JWT_SECRET", "never"),
            ("region", "case matters"),
        ]
        .map(|(k, v)| (k.to_owned(), v.to_owned()));
        let env = project.workflow_env(vars);
        assert_eq!(
            env.keys().map(String::as_str).collect::<Vec<_>>(),
            ["BLOK_PUBLIC_APP_URL", "REGION"]
        );
        assert_eq!(env["REGION"], "eu");
    }

    #[test]
    fn defaults_http_errors_merge_into_workflows_without_overwriting_overrides() {
        let dir = std::env::temp_dir().join(format!("blok-defaults-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("workflows")).unwrap();
        std::fs::write(
            dir.join("blok.json"),
            r#"{"name":"demo","version":"0.1.0","defaults":{"httpErrors":{"not_found":404,"forbidden":403},"cors":[{"prefix":"/","origins":["https://a.io"]},{"prefix":"/item","origins":["*"],"maxAge":5}],"errorBody":[{"prefix":"/it","body":{"error":"${message}"}}]}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("workflows/item.json"),
            r#"{"name":"Item","version":"1.0.0","trigger":{"http":{"method":"GET","path":"/item","errors":{"forbidden":401},"errorBody":{"codes":{"not_found":{"status":410}}}}},"steps":[]}"#,
        )
        .unwrap();

        let loaded = load_project_units(&dir).unwrap();
        let http = loaded.workflows[0]
            .1
            .trigger
            .as_ref()
            .unwrap()
            .http
            .as_ref()
            .unwrap();
        assert_eq!(http.errors.get("not_found"), Some(&404));
        assert_eq!(http.errors.get("forbidden"), Some(&401));
        let shape = http.error_body.as_ref().unwrap();
        assert_eq!(shape.body.as_ref().unwrap()["error"], "${message}");
        assert_eq!(shape.codes["not_found"].status, Some(410));
        let cors = http.cors.as_ref().unwrap();
        assert_eq!((cors.origins[0].as_str(), cors.max_age), ("*", Some(5)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_default_timeout_reaches_the_workflows_that_say_nothing() {
        let dir = std::env::temp_dir().join(format!("blok-default-timeout-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("workflows")).unwrap();
        let config = r#"{"name":"demo","version":"0.1.0","defaults":{"timeout":{"running":"5m"}}}"#;
        std::fs::write(dir.join("blok.json"), config).unwrap();
        for (name, own) in [
            ("bare", ""),
            ("own", r#","timeout":"1h""#),
            ("without", r#","timeout":"none""#),
        ] {
            let wf = format!(r#"{{"name":"{name}","version":"1.0.0","steps":[]{own}}}"#);
            std::fs::write(dir.join(format!("workflows/{name}.json")), wf).unwrap();
        }
        let loaded = load_project_units(&dir).unwrap();
        let limits = |name: &str| {
            let (_, wf) = loaded
                .workflows
                .iter()
                .find(|(_, wf)| wf.name == name)
                .unwrap();
            let found = wf.timeout.as_ref().unwrap().limits().unwrap();
            (found.total, found.running)
        };
        assert_eq!(limits("bare"), (None, Some(300_000)));
        assert_eq!(limits("own"), (Some(3_600_000), None));
        assert_eq!(limits("without"), (None, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn defaults_response_headers_reach_every_http_workflow_and_its_own_win() {
        let dir = std::env::temp_dir().join(format!("blok-default-headers-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("workflows")).unwrap();
        std::fs::write(
            dir.join("blok.json"),
            r#"{"name":"demo","version":"0.1.0","defaults":{"response":{"headers":{"cache-control":"no-store","x-content-type-options":"nosniff"}}}}"#,
        )
        .unwrap();
        let http = r#""trigger":{"http":{"method":"GET","path":"/p"}}"#;
        for (name, rest) in [
            (
                "own",
                format!(r#"{http},"response":{{"headers":{{"Cache-Control":"max-age=60"}}}}"#),
            ),
            ("bare", http.to_owned()),
            (
                "job",
                r#""trigger":{"cron":{"schedule":"0 * * * *"}}"#.to_owned(),
            ),
        ] {
            let wf = format!(r#"{{"name":"{name}","version":"1.0.0",{rest},"steps":[]}}"#);
            std::fs::write(dir.join(format!("workflows/{name}.json")), wf).unwrap();
        }
        let loaded = load_project_units(&dir).unwrap();
        let response = |name: &str| {
            let (_, wf) = loaded
                .workflows
                .iter()
                .find(|(_, w)| w.name == name)
                .unwrap();
            wf.response.clone()
        };
        let own = response("own").unwrap().headers;
        assert_eq!(
            own.get("Cache-Control").map(String::as_str),
            Some("max-age=60")
        );
        assert_eq!(own.get("cache-control"), None, "{own:?}");
        assert_eq!(own["x-content-type-options"], "nosniff");
        assert_eq!(response("bare").unwrap().headers.len(), 2);
        assert_eq!(response("job"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_http_query_schema_may_ref_a_project_schema() {
        let dir = std::env::temp_dir().join(format!("blok-query-ref-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("workflows/v1/list")).unwrap();
        std::fs::create_dir_all(dir.join("schemas")).unwrap();
        std::fs::write(
            dir.join("schemas/list-query.json"),
            r#"{"type":"object","properties":{"page":{"type":"integer"}}}"#,
        )
        .unwrap();
        let file = dir.join("workflows/v1/list/list.json");
        let wf = |target: &str| {
            format!(
                r#"{{"name":"list","version":"1.0.0","trigger":{{"http":{{"method":"GET","path":"/list",
                "query":{{"$ref":"{target}"}}}}}},"steps":[]}}"#
            )
        };
        std::fs::write(&file, wf("../../../schemas/list-query.json")).unwrap();
        let loaded = load_project_units(&dir).unwrap();
        let trigger = loaded.workflows[0].1.trigger.as_ref().unwrap();
        let query = trigger.http.as_ref().unwrap().query.as_ref().unwrap();
        assert!(
            query.properties.as_ref().unwrap().contains_key("page"),
            "{query:?}"
        );
        std::fs::write(&file, wf("../../../schemas/gone.json")).unwrap();
        let err = load_project_units(&dir).unwrap_err();
        assert!(err.message.contains("gone.json"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rust_workflow_files_load_with_their_node_paths_read_as_node_ids() {
        let dir = std::env::temp_dir().join(format!("blok-rust-wf-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("nodes/v1/create-order")).unwrap();
        std::fs::create_dir_all(dir.join("workflows/v1/orders")).unwrap();
        std::fs::write(
            dir.join("blok.json"),
            r#"{"name":"demo","version":"0.1.0"}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("nodes/v1/create-order/create-order.contract.json"),
            r#"{"id":"shop/create-order@1","input":{"type":"object"},"output":{"type":"object"}}"#,
        )
        .unwrap();
        let source = r#"
use blok::prelude::*;

#[workflow(http = "POST /orders")]
async fn orders(request: Request<NewOrder>) -> Flow<Order> {
    let order = step(shop::create_order, NewOrder { sku: request.body.sku }).await?;
    Ok(order)
}
"#;
        let file = dir.join("workflows/v1/orders/orders.rs");
        std::fs::write(&file, source).unwrap();
        let types = "pub struct NewOrder { pub sku: String }\n";
        std::fs::write(dir.join("workflows/v1/orders/types.rs"), types).unwrap();

        let loaded = load_project_units(&dir).unwrap();
        assert_eq!(loaded.workflows.len(), 1, "types.rs holds no workflow");
        let (id, wf) = &loaded.workflows[0];
        assert_eq!(id, "workflows/orders@1");
        let wf = serde_json::to_value(wf).unwrap();
        assert_eq!(wf["steps"][0]["node"], json!("shop/create-order@1"));
        assert_eq!(wf["trigger"]["http"]["path"], json!("/orders"));

        std::fs::create_dir_all(dir.join("workflows/v1/quote")).unwrap();
        let ts = r#"
export default workflow({ trigger: http.get("/quote") }, async ({ request, step }) => {
  const order = await step(shop.createOrder, { sku: request.query.sku });
  return { order: order.id };
});
"#;
        std::fs::write(dir.join("workflows/v1/quote/quote.ts"), ts).unwrap();
        let loaded = load_project_units(&dir).unwrap();
        let (id, wf) = &loaded.workflows[1];
        assert_eq!(id, "workflows/quote@1");
        let wf = serde_json::to_value(wf).unwrap();
        assert_eq!(wf["steps"][0]["node"], json!("shop/create-order@1"));
        assert_eq!(wf["result"]["order"], json!("${order.id}"));

        std::fs::write(&file, source.replace("create_order", "create_ordr")).unwrap();
        let error = load_project_units(&dir).unwrap_err().message;
        assert!(
            error.contains("orders.rs:6:22: `shop::create_ordr` is not a node of this project"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_editor_schema_lets_a_step_call_a_workflow() {
        let dir = std::env::temp_dir().join(format!("blok-wf-step-{}", std::process::id()));
        let wf = dir.join("workflows/v1/charge");
        std::fs::create_dir_all(&wf).unwrap();
        std::fs::write(
            wf.join("charge.json"),
            r#"{"name":"charge","version":"1.0.0","steps":[]}"#,
        )
        .unwrap();
        let path = write_dynamic_workflow_schema(&dir, &BTreeMap::new()).unwrap();
        let schema: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let ids = &schema["$defs"]["step"]["properties"]["node"]["enum"];
        let ids: Vec<&str> = ids
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(ids.contains(&"workflows/charge@1"), "{ids:?}");
        assert!(ids.contains(&"db/query@1"), "{ids:?}");
        let retries = &schema["$defs"]["step"]["properties"]["retries"];
        assert_eq!(
            (&retries["type"], &retries["minimum"]),
            (&json!("integer"), &json!(0))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nested_versioned_workflows_derive_unique_canonical_ids() {
        let root = Path::new("/app/workflows");
        assert_eq!(
            workflow_key_from_path(root, Path::new("/app/workflows/hello.json")),
            "hello"
        );
        assert_eq!(
            workflow_key_from_path(root, Path::new("/app/workflows/v1/hello/hello.json")),
            "hello"
        );
        assert_eq!(
            workflow_key_from_path(
                root,
                Path::new("/app/workflows/v1/issues/create/create.json")
            ),
            "issues/create"
        );
        assert_eq!(
            workflow_key_from_path(root, Path::new("/app/workflows/v1/cycles/create.json")),
            "cycles/create"
        );
    }
}
