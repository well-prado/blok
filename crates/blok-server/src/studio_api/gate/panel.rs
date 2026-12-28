//! The panel that knows who may see what (BLOK-547): it trades a ticket, server to server, for what
//! opens one project.

use std::collections::BTreeMap;
use std::sync::{PoisonError, RwLock};
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode, header};
use blok_domain::{BlokError, ErrorCategory, parse_rfc3339_ms};
use blok_engine::studio_access::Permission;
use reqwest::Url;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::sessions::hash_of;
use crate::with_extra_roots;

const PATIENCE: Duration = Duration::from_secs(10);
/// A trade is a few names and keys; more is not the panel.
const ANSWER_MAX: usize = 256 * 1024;
/// A page of log lines.
const LINES_MAX: usize = 16 * 1024 * 1024;
/// Shorter, and somebody could guess it.
const SECRET_MIN: usize = 32;

/// Where tickets come from, and how this service says who it is.
pub struct Panel {
    origin: String,
    redeem: Url,
    secret: String,
    http: reqwest::Client,
}

impl std::fmt::Debug for Panel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Panel")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

/// What a ticket gives. Its address and keys are secrets: they stay in memory while a session of
/// the project is open, and neither this nor any error prints them.
pub struct Grant {
    pub project: String,
    pub name: String,
    /// The app's own address: what somebody does here is done there.
    pub url: Option<String>,
    pub who: String,
    /// One person whatever they are called.
    pub person: String,
    pub can: Vec<Permission>,
    pub database_url: String,
    /// The app's journal key, then the ones that only open older runs.
    pub journal_keys: Vec<String>,
    /// The connections the panel gives the app, each with the names of its fields and no value;
    /// `None` when the panel does not say.
    pub connections: Option<BTreeMap<String, Vec<String>>>,
    /// What this person reads the app's log lines by, where the panel keeps them.
    pub logs: Option<String>,
    /// The project's repository, where the panel has one linked: what is edited here goes there.
    pub git: Option<GrantedGit>,
    pub ends_at_ms: u64,
}

/// Where the project's files are, and what writes them (BLOK-458, CLOUD-513).
#[derive(Clone, Deserialize)]
pub struct GrantedGit {
    /// `owner/name`.
    pub repository: String,
    /// The branch that is deployed.
    pub branch: String,
    /// The project's folder in the repository.
    #[serde(default)]
    pub folder: Option<String>,
    /// `pull_request` or `merge`, as blok.json's `"studio": { "git": { "publish" } }`.
    #[serde(default)]
    pub publish: Option<String>,
    #[serde(default)]
    pub api: Option<String>,
    /// `github` when absent, `gitlab`, `bitbucket` or `bitbucket_server` (CLOUD-627).
    #[serde(default)]
    pub server: Option<String>,
    /// The address of a server of one's own.
    #[serde(default)]
    pub url: Option<String>,
    /// Bitbucket: the email of the account the token is of, for an API token.
    #[serde(default)]
    pub user: Option<String>,
    /// The authority (PEM) of a server whose certificate no public one signed.
    #[serde(default)]
    pub ca: Option<String>,
    /// The narrowest there is, and short where the server has such: each ticket brings one.
    pub token: String,
}

impl std::fmt::Debug for GrantedGit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GrantedGit")
            .field("repository", &self.repository)
            .field("branch", &self.branch)
            .finish_non_exhaustive()
    }
}

impl GrantedGit {
    /// What makes it another project to open; the token does not.
    pub(super) fn parts(&self) -> [&str; 9] {
        [
            &self.repository,
            &self.branch,
            self.folder.as_deref().unwrap_or_default(),
            self.publish.as_deref().unwrap_or_default(),
            self.api.as_deref().unwrap_or_default(),
            self.server.as_deref().unwrap_or_default(),
            self.url.as_deref().unwrap_or_default(),
            self.user.as_deref().unwrap_or_default(),
            self.ca.as_deref().unwrap_or_default(),
        ]
    }
}

/// The newest token of a repository, for as long as somebody has its project open.
#[derive(Default)]
pub struct GitToken(RwLock<String>);

impl GitToken {
    pub fn set(&self, token: &str) {
        let mut kept = self.0.write().unwrap_or_else(PoisonError::into_inner);
        token.clone_into(&mut kept);
    }

    #[must_use]
    pub fn get(&self) -> String {
        let kept = self.0.read().unwrap_or_else(PoisonError::into_inner);
        kept.clone()
    }
}

impl std::fmt::Debug for GitToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GitToken")
    }
}

impl std::fmt::Debug for Grant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Grant")
            .field("project", &self.project)
            .field("can", &self.can)
            .finish_non_exhaustive()
    }
}

/// Why the panel gave no log lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoLines {
    /// The pass ended, or the person may no longer see the project.
    Pass,
    /// What keeps the lines did not answer the panel.
    Store,
    Panel,
}

/// Why a ticket opened nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoGrant {
    /// Used, expired, made up, or of another project: the panel does not say which.
    Ticket,
    NoDatabase,
    OwnDatabase,
    /// The panel does not know this service.
    Service,
    /// It did not answer, or not with a trade.
    Panel,
}

#[derive(Deserialize)]
struct Traded {
    project: TradedProject,
    who: TradedWho,
    can: Vec<String>,
    database_url: String,
    #[serde(default)]
    journal_keys: Vec<String>,
    #[serde(default)]
    connections: Option<Vec<TradedConnection>>,
    #[serde(default)]
    logs: Option<TradedLogs>,
    git: Option<GrantedGit>,
    /// The same for a server that is not github.com (CLOUD-627), under a name of its own: a Studio
    /// that only knows GitHub would send the token there.
    #[serde(default)]
    git_server: Option<GrantedGit>,
    ends_at: String,
}

#[derive(Deserialize)]
struct TradedConnection {
    name: String,
    #[serde(default)]
    fields: Vec<String>,
}

#[derive(Deserialize)]
struct TradedLogs {
    pass: String,
}

#[derive(Deserialize)]
struct TradedProject {
    id: String,
    name: String,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Deserialize)]
struct TradedWho {
    #[serde(default)]
    id: Option<String>,
    name: String,
}

impl Panel {
    /// The panel at `address`, which knows this service by `secret`.
    pub fn new(address: &str, secret: &str) -> Result<Self, BlokError> {
        let url = Url::parse(address.trim()).ok();
        let safe = url.filter(|url| url.scheme() == "https" || is_this_machine(url));
        let url = safe.ok_or_else(|| {
            refused(format!("--tickets is the panel's https address, such as https://cloud.example.com, not \"{address}\"."))
        })?;
        if secret.len() < SECRET_MIN {
            return Err(refused(format!(
                "The secret this Studio shares with the panel has {SECRET_MIN} characters or more."
            )));
        }
        let origin = url.origin().ascii_serialization();
        let redeem = Url::parse(&format!("{origin}/v1/studio/redeem"));
        let http = with_extra_roots(reqwest::Client::builder())
            .timeout(PATIENCE)
            // Where it sends us, the secret would go too.
            .redirect(reqwest::redirect::Policy::none())
            .build();
        let broken = |e: &dyn std::fmt::Display| refused(format!("The panel: {e}"));
        Ok(Self {
            redeem: redeem.map_err(|e| broken(&e))?,
            http: http.map_err(|e| broken(&e))?,
            secret: secret.to_owned(),
            origin,
        })
    }

    #[must_use]
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Whether the panel is on this machine: somebody is trying the two together.
    #[must_use]
    pub fn is_here(&self) -> bool {
        is_this_machine(&self.redeem)
    }

    /// Whether `headers` are of the panel, which says so with the secret both know. Compared by hash:
    /// how long it takes tells nothing of the secret.
    pub(super) fn sent(&self, headers: &HeaderMap) -> bool {
        let sent = headers.get(header::AUTHORIZATION);
        let sent = sent.and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "));
        sent.is_some_and(|sent| hash_of([sent]) == hash_of([self.secret.as_str()]))
    }

    pub(super) async fn redeem(&self, ticket: &str, project: &str) -> Result<Grant, NoGrant> {
        let ask = json!({ "ticket": ticket, "project_id": project });
        let ask = self.http.post(self.redeem.clone()).json(&ask);
        let answer = ask.bearer_auth(&self.secret).send().await;
        let answer = answer.map_err(|_| NoGrant::Panel)?;
        let status = answer.status();
        let body = read(answer, ANSWER_MAX).await.ok_or(NoGrant::Panel)?;
        match status {
            StatusCode::OK => granted(&body, project).ok_or(NoGrant::Panel),
            StatusCode::UNAUTHORIZED => Err(NoGrant::Service),
            StatusCode::FORBIDDEN => Err(NoGrant::Ticket),
            StatusCode::CONFLICT => Err(match code(&body).as_deref() {
                Some("own_database") => NoGrant::OwnDatabase,
                Some("no_database") => NoGrant::NoDatabase,
                _ => NoGrant::Panel,
            }),
            _ => Err(NoGrant::Panel),
        }
    }

    /// What the panel answers about an app's log lines at `/v1/studio/<path>`.
    pub(super) async fn logs<T: DeserializeOwned>(
        &self,
        path: &str,
        ask: &Value,
    ) -> Result<T, NoLines> {
        let url = self.redeem.join(path).map_err(|_| NoLines::Panel)?;
        let ask = self.http.post(url).json(ask).bearer_auth(&self.secret);
        let answer = ask.send().await.map_err(|_| NoLines::Panel)?;
        let status = answer.status();
        let body = read(answer, LINES_MAX).await.ok_or(NoLines::Panel)?;
        match status {
            StatusCode::OK => serde_json::from_slice(&body).map_err(|_| NoLines::Panel),
            StatusCode::FORBIDDEN => Err(NoLines::Pass),
            StatusCode::CONFLICT => Err(NoLines::Store),
            _ => Err(NoLines::Panel),
        }
    }
}

async fn read(mut answer: reqwest::Response, most: usize) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = answer.chunk().await.ok()? {
        if body.len() + chunk.len() > most {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    Some(body)
}

/// The code of an error, as BLOK writes one (`{ "error": "code" }`) or in an object of its own.
fn code(body: &[u8]) -> Option<String> {
    let body: Value = serde_json::from_slice(body).ok()?;
    let error = &body["error"];
    let code = error.as_str().or_else(|| error["code"].as_str());
    code.map(str::to_owned)
}

/// The trade, when it is one of `project`: a panel that answered about another would open it under
/// this one's address.
fn granted(body: &[u8], project: &str) -> Option<Grant> {
    let traded: Traded = serde_json::from_slice(body).ok()?;
    if traded.project.id != project {
        return None;
    }
    let git = traded.git.or(traded.git_server);
    let mut can: Vec<Permission> = traded
        .can
        .iter()
        .filter_map(|name| Permission::parse(name))
        // A workflow changes through Git: with no repository there is nothing to edit, whatever
        // the panel says.
        .filter(|one| *one != Permission::Edit || git.is_some())
        .collect();
    can.sort_unstable();
    can.dedup();
    can.contains(&Permission::See).then_some(())?;
    // Without an id, a name is one person's in one project alone.
    let named = || format!("{project} {}", traded.who.name);
    let person = traded.who.id.clone().unwrap_or_else(named);
    Some(Grant {
        person,
        project: traded.project.id,
        name: traded.project.name,
        url: traded.project.url.filter(|url| !url.is_empty()),
        who: traded.who.name,
        can,
        database_url: traded.database_url,
        journal_keys: traded.journal_keys,
        connections: traded.connections.map(|all| {
            let named = all.into_iter().map(|one| (one.name, one.fields));
            named.collect()
        }),
        logs: traded.logs.map(|logs| logs.pass),
        git,
        ends_at_ms: parse_rfc3339_ms(&traded.ends_at).ok()?,
    })
}

fn is_this_machine(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default();
    url.scheme() == "http" && matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

fn refused(message: String) -> BlokError {
    let category = ErrorCategory::Configuration;
    BlokError::new("invalid_panel", message, "studio.serve", category)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn secret() -> String {
        "x".repeat(SECRET_MIN)
    }

    #[test]
    fn the_secret_only_goes_to_https_or_to_this_machine() {
        let of = |url| {
            Panel::new(url, &secret())
                .map(|p| p.origin().to_owned())
                .ok()
        };
        let panel = Some("https://cloud.example.com".to_owned());
        assert_eq!(of("https://cloud.example.com/"), panel);
        assert_eq!(of("https://cloud.example.com/x?y"), panel);
        assert!(of("http://127.0.0.1:3000").is_some() && of("http://localhost").is_some());
        for url in [
            "http://cloud.example.com",
            "http://127.0.0.1.example.com",
            "x",
            "file:///etc",
        ] {
            assert_eq!(of(url), None, "{url}");
        }
        assert!(Panel::new("https://a.example", "short").is_err());
    }

    fn trade(change: impl Fn(&mut Value)) -> Option<Grant> {
        let mut body = json!({
            "project": { "id": "p_1", "name": "shop", "url": "" },
            "who": { "id": "usr_1", "name": "Ana" },
            "can": ["operate", "see", "edit", "fly"],
            "database_url": "postgres://the-address",
            "journal_keys": ["a-key"],
            "connections": [{ "name": "stripe", "fields": ["apiKey"] }],
            "logs": { "pass": "a-pass" },
            "ends_at": "2026-12-27T12:10:00.000Z",
        });
        change(&mut body);
        granted(body.to_string().as_bytes(), "p_1")
    }

    #[test]
    fn a_trade_is_of_this_project_and_gives_editing_only_with_a_repository() {
        let grant = trade(|_| {}).unwrap();
        assert_eq!(grant.can, [Permission::See, Permission::Operate]);
        assert_eq!(grant.person, "usr_1");
        let unnamed = trade(|body| body["who"] = json!({ "name": "Ana" })).unwrap();
        assert_eq!(unnamed.person, "p_1 Ana");
        assert_eq!(grant.url, None);
        assert_eq!(grant.ends_at_ms, 1_798_373_400_000);
        assert!(trade(|body| body["project"]["id"] = json!("p_2")).is_none());
        assert!(trade(|body| body["can"] = json!(["operate"])).is_none());
        assert!(trade(|body| body["ends_at"] = json!("soon")).is_none());
        assert_eq!(grant.connections.as_ref().unwrap()["stripe"], ["apiKey"]);
        assert_eq!(grant.logs.as_deref(), Some("a-pass"));
        let shown = format!("{grant:?}");
        for secret in ["the-address", "a-key", "a-pass"] {
            assert!(!shown.contains(secret), "{shown}");
        }
        // A panel from before it said these.
        let older = trade(|body| {
            let body = body.as_object_mut().unwrap();
            body.retain(|key, _| key != "connections" && key != "logs");
        });
        let older = older.unwrap();
        assert!(older.connections.is_none() && older.logs.is_none());
        let git = json!({ "repository": "ana/shop", "branch": "main", "token": "a-token" });
        let with = trade(|body| body["git"] = git.clone()).unwrap();
        assert!(with.can.contains(&Permission::Edit));
        // Of a server that a Studio from before it was known would not know (CLOUD-627).
        let mut there = git.clone();
        there["server"] = json!("gitlab");
        there["url"] = json!("https://git.example.com");
        let elsewhere = trade(|body| body["git_server"] = there.clone()).unwrap();
        assert!(elsewhere.can.contains(&Permission::Edit));
        let given = elsewhere.git.as_ref().unwrap();
        assert_eq!(given.server.as_deref(), Some("gitlab"));
        assert_ne!(given.parts(), with.git.as_ref().unwrap().parts());
        for grant in [grant, with, elsewhere] {
            let shown = format!("{grant:?}");
            let secret = ["the-address", "a-key", "a-token"];
            assert!(!secret.iter().any(|word| shown.contains(word)), "{shown}");
        }
    }
}
