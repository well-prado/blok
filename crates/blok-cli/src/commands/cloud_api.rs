//! `blokctl cloud login|logout|whoami` and `blokctl cloud deploy` through the BLOK Cloud panel's
//! API, the way `vercel login` and `vercel deploy` work: the CLI signs in as a person (OAuth 2.0
//! device authorization grant, RFC 8628), and every deploy is a deploy of that person's project in
//! the panel, which builds and releases it, so the panel shows every app, deploy and log.
//!
//! The session lives in `~/.blokcloud/auth.json` (mode 0600): the panel URL, the email, a
//! 15-minute access token and the single-use refresh token that renews it (30 days, like a panel
//! sign-in). A deploy uploads the project folder (files git tracks or would track, never
//! `.blok/*.secret.json`, `.env*`, `node_modules/` or `target/`) to the registry's build storage
//! through a short-lived upload URL, then asks the panel to deploy it. Connection values cross
//! the API sealed (`e2.` envelopes: P-256 ECDH, HKDF-SHA256, AES-256-GCM), so the panel's run
//! journal never holds them in plain text.
//!
//! In CI, `BLOK_CLOUD_TOKEN` (an API token, `bkc_...`, made on the panel's Tokens page) stands in
//! for the saved session: it is exchanged at `POST /v1/tokens/exchange` for the same 15-minute
//! access token, renewed the same way, and nothing is written to `~/.blokcloud/`. The panel's URL
//! then comes from `BLOK_CLOUD_URL`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use blok_domain::{BlokError, ErrorCategory};
use ring::rand::{SecureRandom as _, SystemRandom};
use ring::{aead, agreement, hkdf};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::cloud_database::{self, DatabaseChoice};
use crate::project::cli_io;

const NODE: &str = "cli.cloud";
const AUTH_FILE: &str = "auth.json";
const E2_INFO: &[u8] = b"blok-cloud e2";
/// Renew the access token when less than this is left.
const REFRESH_MARGIN_SECS: u64 = 60;
const DEPLOY_TIMEOUT: Duration = Duration::from_mins(25);
/// Path segments never uploaded: VCS data, dependencies and build output.
const SKIP_DIRS: &[&str] = &[".git", "node_modules", "target"];
/// The longest Dockerfile the panel reads; a longer one is uploaded as it is.
const MAX_DOCKERFILE: usize = 65_536;

/// `~/.blokcloud/auth.json`: who the CLI is signed in as, and where.
#[derive(Clone, Serialize, Deserialize)]
pub struct Session {
    pub url: String,
    pub email: String,
    pub token: String,
    /// Unix seconds when `token` expires.
    pub expires_at: u64,
    pub refresh_token: String,
    /// `BLOK_CLOUD_TOKEN`: the session is an exchange of this API token, renewed by exchanging it
    /// again, and never saved.
    #[serde(skip)]
    pub api_token: Option<String>,
}

// Never prints the tokens.
impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("url", &self.url)
            .field("email", &self.email)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

pub(crate) fn cloud_error(message: impl Into<String>) -> BlokError {
    BlokError::new("cloud_failed", message, NODE, ErrorCategory::Dependency)
}

fn not_signed_in() -> BlokError {
    BlokError::new(
        "cloud_unauthenticated",
        "you are not signed in to BLOK Cloud: log in first",
        NODE,
        ErrorCategory::Validation,
    )
    .with_remediation("run `blokctl cloud login --url <your BLOK Cloud panel URL>`, approve the code in the browser, then run your command again")
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn blokcloud_dir() -> Result<PathBuf, BlokError> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .ok_or_else(|| cloud_error("HOME is not set"))?;
    Ok(PathBuf::from(home).join(".blokcloud"))
}

fn auth_path() -> Result<PathBuf, BlokError> {
    Ok(blokcloud_dir()?.join(AUTH_FILE))
}

/// The saved session, if the CLI signed in.
pub fn load_session() -> Result<Option<Session>, BlokError> {
    let path = auth_path()?;
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(cli_io(&format!("read {}", path.display()), &e)),
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|e| cloud_error(format!("{}: {e}", path.display())))
}

/// Refuses, saying how to sign in, when there is neither a saved session nor `BLOK_CLOUD_TOKEN`.
pub fn require_sign_in() -> Result<(), BlokError> {
    if env_api_token().is_some() || load_session()?.is_some() {
        return Ok(());
    }
    Err(not_signed_in())
}

fn save_session(session: &Session) -> Result<(), BlokError> {
    let dir = blokcloud_dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| cli_io("create ~/.blokcloud", &e))?;
    let path = dir.join(AUTH_FILE);
    let text = serde_json::to_string_pretty(session)
        .map_err(|e| cloud_error(format!("auth.json: {e}")))?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(&path)
        .map_err(|e| cli_io(&format!("write {}", path.display()), &e))?;
    std::io::Write::write_all(&mut file, text.as_bytes())
        .map_err(|e| cli_io(&format!("write {}", path.display()), &e))
}

fn http_client() -> Result<reqwest::Client, BlokError> {
    reqwest::Client::builder()
        .timeout(Duration::from_mins(2))
        .user_agent(client_name())
        .build()
        .map_err(|e| cloud_error(format!("http client: {e}")))
}

fn client_name() -> String {
    format!(
        "blokctl {} on {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS
    )
}

/// The panel's origin: `--url`, else `BLOK_CLOUD_URL`, else the saved session's.
fn panel_url(explicit: Option<&str>) -> Result<String, BlokError> {
    let from_env = std::env::var("BLOK_CLOUD_URL")
        .ok()
        .filter(|v| !v.is_empty());
    let saved = load_session()?.map(|s| s.url);
    let url = explicit
        .map(ToOwned::to_owned)
        .or(from_env)
        .or(saved)
        .ok_or_else(|| {
            cloud_error("no BLOK Cloud URL")
                .with_remediation("pass --url with your panel's address (or set BLOK_CLOUD_URL)")
        })?;
    let url = url.trim_end_matches('/').to_owned();
    if !(url.starts_with("https://")
        || url.starts_with("http://127.0.0.1")
        || url.starts_with("http://localhost"))
    {
        return Err(cloud_error(format!("{url}: the panel must be https")));
    }
    Ok(url)
}

/// Reads an API answer: the JSON body, or the panel's `{ error, message }` as an error.
async fn read_json(response: reqwest::Response, what: &str) -> Result<Value, BlokError> {
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| cloud_error(format!("{what}: {e}")))?;
    let body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if status.is_success() {
        return Ok(body);
    }
    let code = body["error"].as_str().unwrap_or("http_error");
    let message = body["message"].as_str().unwrap_or(text.as_str());
    Err(BlokError::new(
        code,
        format!("{what}: {message} (HTTP {})", status.as_u16()),
        NODE,
        ErrorCategory::Dependency,
    ))
}

fn session_from(url: &str, body: &Value) -> Result<Session, BlokError> {
    let field = |key: &str| {
        body[key]
            .as_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| cloud_error(format!("the panel's session has no {key}")))
    };
    Ok(Session {
        url: url.to_owned(),
        email: field("email")?,
        token: field("token")?,
        expires_at: now_secs() + body["expiresIn"].as_u64().unwrap_or(900),
        refresh_token: field("refreshToken")?,
        api_token: None,
    })
}

/// `BLOK_CLOUD_TOKEN`, when set and not empty.
fn env_api_token() -> Option<String> {
    std::env::var("BLOK_CLOUD_TOKEN")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// Trades an API token for a session at `POST /v1/tokens/exchange`.
async fn exchange_token(
    http: &reqwest::Client,
    url: &str,
    api_token: &str,
) -> Result<Session, BlokError> {
    let response = http
        .post(format!("{url}/v1/tokens/exchange"))
        .json(&json!({ "token": api_token }))
        .send()
        .await
        .map_err(|e| cloud_error(format!("reach {url}: {e}")))?;
    let body = read_json(response, "exchange BLOK_CLOUD_TOKEN")
        .await
        .map_err(|e| match e.code.as_str() {
            "unauthorized" => e.with_remediation(
                "BLOK_CLOUD_TOKEN is unknown, revoked or expired: make a new one on the panel's Tokens page",
            ),
            _ => e,
        })?;
    let token = body["token"]
        .as_str()
        .ok_or_else(|| cloud_error("the panel's exchange has no token"))?;
    Ok(Session {
        url: url.to_owned(),
        email: body["email"]
            .as_str()
            .or_else(|| body["userId"].as_str())
            .unwrap_or("api token")
            .to_owned(),
        token: token.to_owned(),
        expires_at: now_secs() + body["expiresIn"].as_u64().unwrap_or(900),
        refresh_token: String::new(),
        api_token: Some(api_token.to_owned()),
    })
}

/// Opens the approval page in the default browser; the printed URL is the fallback.
pub(crate) fn open_browser(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        ("open", vec![url])
    } else if cfg!(windows) {
        ("cmd", vec!["/C", "start", "", url])
    } else {
        ("xdg-open", vec![url])
    };
    let _ = Command::new(opener.0)
        .args(&opener.1)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// `blokctl cloud login`: device code, approval in the panel, session saved.
pub async fn cmd_cloud_login(url: Option<&str>, no_browser: bool) -> Result<String, BlokError> {
    let url = panel_url(url)?;
    let http = http_client()?;
    let start = http
        .post(format!("{url}/cli/login"))
        .json(&json!({ "client": client_name() }))
        .send()
        .await
        .map_err(|e| cloud_error(format!("reach {url}: {e}")))?;
    let start = read_json(start, "start the sign-in").await?;
    let code = start["user_code"].as_str().unwrap_or_default();
    let device = start["device_code"].as_str().unwrap_or_default();
    let link = start["verification_uri_complete"]
        .as_str()
        .unwrap_or_default();
    if device.is_empty() || code.is_empty() {
        return Err(cloud_error("the panel answered no device code"));
    }
    eprintln!("blok cloud: your code is {code}");
    eprintln!("blok cloud: approve it at {link}");
    if !no_browser {
        open_browser(link);
    }
    let interval = Duration::from_secs(start["interval"].as_u64().unwrap_or(2).max(1));
    let deadline =
        Instant::now() + Duration::from_secs(start["expires_in"].as_u64().unwrap_or(600));
    let session = poll_token(&http, &url, device, interval, deadline).await?;
    save_session(&session)?;
    Ok(format!("Signed in to {url} as {}\n", session.email))
}

async fn poll_token(
    http: &reqwest::Client,
    url: &str,
    device: &str,
    interval: Duration,
    deadline: Instant,
) -> Result<Session, BlokError> {
    while Instant::now() < deadline {
        tokio::time::sleep(interval).await;
        let response = http
            .post(format!("{url}/cli/token"))
            .json(&json!({ "device_code": device }))
            .send()
            .await
            .map_err(|e| cloud_error(format!("reach {url}: {e}")))?;
        match read_json(response, "sign in").await {
            Ok(body) => return session_from(url, &body),
            Err(e) if e.code == "authorization_pending" => {}
            Err(e) => return Err(e),
        }
    }
    Err(cloud_error("the code expired before it was approved")
        .with_remediation("run `blokctl cloud login` again"))
}

/// `blokctl cloud logout`: ends the session in the panel and forgets it here.
pub async fn cmd_cloud_logout() -> Result<String, BlokError> {
    let Some(session) = load_session()? else {
        return Ok("Not signed in.\n".to_owned());
    };
    let http = http_client()?;
    let revoked = http
        .post(format!("{}/cli/logout", session.url))
        .json(&json!({ "refreshToken": session.refresh_token }))
        .send()
        .await;
    if let Err(e) = revoked {
        eprintln!(
            "blok cloud: could not reach the panel to end the session ({e}); forgetting it here"
        );
    }
    let path = auth_path()?;
    std::fs::remove_file(&path).map_err(|e| cli_io(&format!("remove {}", path.display()), &e))?;
    Ok(format!("Signed out of {}\n", session.url))
}

/// `blokctl cloud whoami`.
pub async fn cmd_cloud_whoami() -> Result<String, BlokError> {
    let mut api = Api::signed_in().await?;
    let me = api.get("/auth/me", "read the account").await?;
    let email = me["email"]
        .as_str()
        .unwrap_or(api.session.email.as_str())
        .to_owned();
    Ok(format!("{email} on {}\n", api.session.url))
}

/// The signed-in panel API: renews the access token before it expires.
#[derive(Debug)]
pub struct Api {
    http: reqwest::Client,
    pub session: Session,
}

impl Api {
    pub async fn signed_in() -> Result<Self, BlokError> {
        let http = http_client()?;
        if let Some(api_token) = env_api_token() {
            let url = panel_url(None)?;
            let session = exchange_token(&http, &url, &api_token).await?;
            return Ok(Self { http, session });
        }
        let session = load_session()?.ok_or_else(not_signed_in)?;
        let mut api = Self { http, session };
        api.fresh().await?;
        Ok(api)
    }

    /// A session on the panel at `url` from the API token `api_token` (exchanged at
    /// `POST /v1/tokens/exchange`), whatever the saved session says: `cloud bootstrap` talks to
    /// the control plane it just started on loopback.
    pub async fn with_token(url: &str, api_token: &str) -> Result<Self, BlokError> {
        let http = http_client()?;
        let url = url.trim_end_matches('/');
        let session = exchange_token(&http, url, api_token).await?;
        Ok(Self { http, session })
    }

    /// A one-day API token of the person who signs in with `credentials` (`{ email, password }`) at
    /// `path`: `/auth/signup` makes an install's owner, `/auth/login` signs in someone who exists.
    pub async fn operator_token(
        url: &str,
        path: &str,
        credentials: &Value,
    ) -> Result<String, BlokError> {
        let http = http_client()?;
        let unreachable = |e: reqwest::Error| cloud_error(format!("reach {url}: {e}"));
        let request = http.post(format!("{url}{path}")).json(credentials);
        let session = request.send().await.map_err(unreachable)?;
        let session = read_json(session, "sign the owner in").await?;
        let made = http
            .post(format!("{url}/v1/tokens"))
            .bearer_auth(session["token"].as_str().unwrap_or_default())
            .json(&json!({ "name": "blokctl cloud bootstrap", "expires_in_days": 1 }))
            .send()
            .await
            .map_err(unreachable)?;
        let made = read_json(made, "make the bootstrap's API token").await?;
        made["token"]
            .as_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| cloud_error("the control plane answered no API token"))
    }

    /// Whether the control plane at `url` has no account yet.
    pub async fn is_first_run(url: &str) -> Result<bool, BlokError> {
        let response = http_client()?
            .get(format!("{url}/auth/signup"))
            .send()
            .await
            .map_err(|e| cloud_error(format!("reach {url}: {e}")))?;
        let status = read_json(response, "ask whether the install is new").await?;
        Ok(status["first_run"].as_bool().unwrap_or(false))
    }

    async fn fresh(&mut self) -> Result<(), BlokError> {
        if self.session.expires_at > now_secs() + REFRESH_MARGIN_SECS {
            return Ok(());
        }
        if let Some(api_token) = self.session.api_token.clone() {
            self.session = exchange_token(&self.http, &self.session.url, &api_token).await?;
            return Ok(());
        }
        let response = self
            .http
            .post(format!("{}/auth/refresh", self.session.url))
            .json(&json!({ "refreshToken": self.session.refresh_token }))
            .send()
            .await
            .map_err(|e| cloud_error(format!("reach {}: {e}", self.session.url)))?;
        let body = read_json(response, "renew the session")
            .await
            .map_err(|e| match e.code.as_str() {
                "invalid_refresh_token" => not_signed_in(),
                _ => e,
            })?;
        let email = self.session.email.clone();
        self.session = session_from(
            &self.session.url,
            &json!({ "email": email, "token": body["token"], "expiresIn": body["expiresIn"], "refreshToken": body["refreshToken"] }),
        )?;
        save_session(&self.session)
    }

    async fn send(
        &mut self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        what: &str,
    ) -> Result<Value, BlokError> {
        self.fresh().await?;
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.session.url))
            .bearer_auth(&self.session.token);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .map_err(|e| cloud_error(format!("{what}: {e}")))?;
        read_json(response, what).await
    }

    pub async fn get(&mut self, path: &str, what: &str) -> Result<Value, BlokError> {
        self.send(reqwest::Method::GET, path, None, what).await
    }

    pub async fn post(&mut self, path: &str, body: &Value, what: &str) -> Result<Value, BlokError> {
        self.send(reqwest::Method::POST, path, Some(body), what)
            .await
    }

    pub async fn patch(
        &mut self,
        path: &str,
        body: &Value,
        what: &str,
    ) -> Result<Value, BlokError> {
        self.send(reqwest::Method::PATCH, path, Some(body), what)
            .await
    }

    pub async fn delete(&mut self, path: &str, what: &str) -> Result<Value, BlokError> {
        self.send(reqwest::Method::DELETE, path, None, what).await
    }

    /// A DELETE that carries a body (`{ confirm_name }`).
    pub async fn delete_with(
        &mut self,
        path: &str,
        body: &Value,
        what: &str,
    ) -> Result<Value, BlokError> {
        self.send(reqwest::Method::DELETE, path, Some(body), what)
            .await
    }

    /// A session on `url` that never needs renewing: the commands' tests, against a mock panel.
    #[cfg(test)]
    pub(crate) fn for_tests(url: &str) -> Result<Self, BlokError> {
        let session = Session {
            url: url.to_owned(),
            email: "dev@example.com".to_owned(),
            token: "t".to_owned(),
            expires_at: now_secs() + 3600,
            refresh_token: "r".to_owned(),
            api_token: None,
        };
        Ok(Self {
            http: http_client()?,
            session,
        })
    }

    /// PUTs the packed context to the upload URL (a SAS: never printed).
    async fn upload(&self, upload_url: &str, bytes: Vec<u8>) -> Result<(), BlokError> {
        let response = self
            .http
            .put(upload_url)
            .header("x-ms-blob-type", "BlockBlob")
            .timeout(Duration::from_mins(10))
            .body(bytes)
            .send()
            .await
            .map_err(|e| cloud_error(format!("upload the project: {}", e.without_url())))?;
        if response.status().is_success() {
            return Ok(());
        }
        Err(cloud_error(format!(
            "upload the project: HTTP {}",
            response.status().as_u16()
        )))
    }
}

/// A secret text whose `Debug` never shows it.
pub struct Redacted(pub String);

impl std::fmt::Debug for Redacted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

// ---- deploy -------------------------------------------------------------------------------

/// What `blokctl cloud deploy` sends through the panel.
#[derive(Debug)]
pub struct ApiDeploy<'a> {
    pub app: &'a str,
    /// `hibernate` or `always_on`, as the panel names plans.
    pub plan: &'a str,
    /// Where a new project goes; `None` leaves it to the panel, and to the project's own region
    /// once it exists.
    pub region: Option<&'a str>,
    /// The team the project is in, by name or id; `None` finds it in any, and makes a new one in the personal team.
    pub team: Option<&'a str>,
    pub base_image: &'a str,
    /// The connections file, sealed field by field before it leaves.
    pub connections: Option<Redacted>,
    pub env: &'a [(String, String)],
    /// `{group, name, public}` when the folder is one service of a project of services
    /// (`blok.json` `services`): the panel runs the group's services side by side, reaching each
    /// other by name, and gives a public URL only to the `public` ones.
    pub service: Option<Value>,
    /// The database to connect when the project has none; `None` stops before anything is made.
    pub database: Option<&'a DatabaseChoice>,
}

/// Deploys the folder as the signed-in person's project: link (or adopt) it, upload the
/// context, queue the deploy, then follow its build log and phases until it is live.
pub async fn deploy_via_api(project_dir: &Path, opts: &ApiDeploy<'_>) -> Result<String, BlokError> {
    let started = Instant::now();
    let mut api = Api::signed_in().await?;
    let link = link_project(project_dir, &mut api, opts).await?;
    let project_id = link["project_id"].as_str().unwrap_or_default().to_owned();
    let body = deploy_body(project_dir, &mut api, &project_id, opts).await?;
    let queued = api
        .post(
            &format!("/v1/projects/{project_id}/cli-deploys"),
            &body,
            "queue the deploy",
        )
        .await?;
    let deploy_id = queued["deploy_id"].as_str().unwrap_or_default().to_owned();
    eprintln!(
        "blok cloud: deploy #{} queued: {}/deploys/{deploy_id}",
        queued["n"], api.session.url
    );
    let done = follow_deploy(&mut api, &deploy_id).await?;
    let panel = format!("{}/deploys/{deploy_id}", api.session.url);
    deploy_outcome(&done, opts.app, started.elapsed().as_secs(), &panel)
}

/// What the finished deploy says to the person. A staged one worked too: with automatic promotion
/// off, the version waits in the panel for somebody to promote it.
fn deploy_outcome(done: &Value, app: &str, secs: u64, panel: &str) -> Result<String, BlokError> {
    let url = done["url"].as_str().unwrap_or_default();
    // A plan that contradicts what the app's triggers call for: it deployed all the same (BLOK-687).
    let warnings = done["execution"]["warnings"].as_array();
    let notes: String = warnings
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .flat_map(|w| ["  Note:  ", w, "\n"])
        .collect();
    match done["status"].as_str() {
        Some("live") => Ok(format!(
            "Deployed {app} in {secs} s\n  URL:   {url}\n  Panel: {panel}\n{notes}"
        )),
        Some("staged") => Ok(format!(
            "Built {app} in {secs} s. It is staged, not live: automatic promotion is off for this project\n  \
             Promote it in the panel: {panel}\n{notes}"
        )),
        _ => Err(cloud_error(deploy_failure(done))
            .with_remediation(format!("read it in the panel: {panel}"))),
    }
}

/// Links (or adopts) the folder's project and gives it the database asked for. Without one, the panel
/// refuses an app that has none before it makes anything, and the error lists the choices.
async fn link_project(
    project_dir: &Path,
    api: &mut Api,
    opts: &ApiDeploy<'_>,
) -> Result<Value, BlokError> {
    let body = link_body(project_dir, opts);
    let link = match api
        .post("/v1/cli/projects", &body, "link the project")
        .await
    {
        Err(e) if e.code == "database_required" => {
            return Err(cloud_database::missing(api, e, opts.app, opts.region).await);
        }
        linked => linked?,
    };
    team_was_read(&link, opts)?;
    if let Some(git) = link["git"].as_str().filter(|g| !g.is_empty()) {
        eprintln!(
            "blok cloud: linked to {git}: every push to it deploys (turn it off in the panel's Settings)"
        );
    } else if let Some(warning) = link["git_warning"].as_str().filter(|w| !w.is_empty()) {
        eprintln!("blok cloud: not linked to GitHub: {warning}");
    }
    if link["adopted"] == json!(true) {
        eprintln!(
            "blok cloud: adopted the existing app {} into the panel",
            opts.app
        );
    } else if link["created"] == json!(true) {
        eprintln!("blok cloud: created the project {} in the panel", opts.app);
    }
    if let Some(database) = opts.database {
        cloud_database::connect(api, &link, database).await?;
    }
    Ok(link)
}

/// A panel from before `--team` ignores it and answers no `team_id`: stop before anything is uploaded.
fn team_was_read(link: &Value, opts: &ApiDeploy<'_>) -> Result<(), BlokError> {
    if opts.team.is_none() || link["team_id"].is_string() {
        return Ok(());
    }
    Err(cloud_error(format!(
        "this panel does not know --team yet: the project {} may be in another team, and nothing was deployed",
        link["slug"].as_str().unwrap_or(opts.app)
    ))
    .with_remediation("move the project to the team in the panel (Settings, General), then deploy without --team"))
}

/// Why a deploy did not go live, in the panel's own words: the step it stopped at and that
/// phase's message ("Connect a database first: ..."), so the terminal says what to do next.
fn deploy_failure(done: &Value) -> String {
    let status = done["status"].as_str().unwrap_or("unknown");
    let step = done["failed_step"]
        .as_str()
        .map(|s| format!(" at {s}"))
        .unwrap_or_default();
    let why = done["phases"]
        .as_array()
        .and_then(|phases| phases.iter().find_map(|p| p["error"].as_str()))
        .map(|e| format!(": {e}"))
        .unwrap_or_default();
    format!("deploy #{} {status}{step}{why}", done["n"])
}

/// What links (or adopts) the folder's project in the panel.
fn link_body(project_dir: &Path, opts: &ApiDeploy<'_>) -> Value {
    let mut body = json!({ "name": opts.app, "plan": opts.plan, "git": git_link(project_dir) });
    if opts.database.is_none() {
        body["check_database"] = json!(true);
    }
    if let Some(region) = opts.region {
        body["region"] = json!(region);
    }
    if let Some(team) = opts.team {
        body["team"] = json!(team);
    }
    if let Some(service) = &opts.service {
        body["service"] = service.clone();
    }
    body
}

/// The `VITE_*` variables this deploy will have, as the file the page app's build reads (CLOUD-315).
async fn client_file(
    project_dir: &Path,
    api: &mut Api,
    project_id: &str,
    sent: &[(String, String)],
) -> Result<Option<String>, BlokError> {
    if !super::client::has_client(project_dir) {
        return Ok(None);
    }
    let settings = api
        .get(
            &format!("/v1/projects/{project_id}/settings"),
            "read the project's variables",
        )
        .await?;
    let (mut vars, secrets) = super::client_env::next_deploy(&settings);
    vars.extend(sent.iter().cloned());
    for key in secrets.iter().filter(|k| k.starts_with("VITE_")) {
        eprintln!(
            "blok cloud: {key} is a secret, so the page's build does not get it: everyone who opens the app could read it"
        );
    }
    super::client_env::vite_file(&vars)
}

/// Asks where to upload to, and sends the Dockerfile's text along: the answer has a `dockerfile` when
/// the panel's registry holds copies of its Docker Hub images, to upload in its place (BLOK-390).
async fn upload_slot(
    project_dir: &Path,
    api: &mut Api,
    project_id: &str,
) -> Result<Value, BlokError> {
    let own = std::fs::read_to_string(project_dir.join("Dockerfile")).unwrap_or_default();
    let body = if own.is_empty() || own.len() > MAX_DOCKERFILE {
        json!({})
    } else {
        json!({ "dockerfile": own })
    };
    let path = format!("/v1/projects/{project_id}/uploads");
    api.post(&path, &body, "get an upload URL").await
}

/// Packs and uploads the folder; the deploy request with its sealed connections.
async fn deploy_body(
    project_dir: &Path,
    api: &mut Api,
    project_id: &str,
    opts: &ApiDeploy<'_>,
) -> Result<Value, BlokError> {
    let client = client_file(project_dir, api, project_id, opts.env).await?;
    let files = upload_files(project_dir)?;
    let slot = upload_slot(project_dir, api, project_id).await?;
    let mut texts: Vec<(&str, &str)> = Vec::new();
    if let Some(text) = &client {
        texts.push((super::client_env::FILE, text));
    }
    // The upload leaves `.git` behind: the app's history learns here who published it.
    let made = super::releases::from_git(project_dir).unwrap_or_default();
    let made = serde_json::to_string(&made).unwrap_or_default();
    texts.push((super::releases::ABOUT_FILE, &made));
    if let Some(text) = slot["dockerfile"].as_str() {
        eprintln!("blok cloud: base images come from the panel's copies, not from Docker Hub");
        texts.push(("Dockerfile", text));
    }
    let bytes = super::cloud_pack::tar_gz(project_dir, &files, &texts)?;
    eprintln!(
        "blok cloud: uploading {} files ({} KiB)",
        files.len(),
        bytes.len() / 1024
    );
    let upload_url = slot["upload_url"].as_str().unwrap_or_default();
    api.upload(upload_url, bytes).await?;
    let (sha, subject) = git_head(project_dir);
    let mut body = json!({
        "source_path": slot["source_path"],
        "detection": detection(project_dir, opts.base_image),
        "message": subject.unwrap_or_else(|| "blokctl cloud deploy".to_owned()),
    });
    if let Some(sha) = sha {
        body["sha"] = json!(sha);
    }
    if let Some(connections) = &opts.connections {
        let key = api.get("/v1/keys/cli", "read the panel's key").await?;
        let kid = key["kid"].as_str().unwrap_or_default();
        body["connections"] = seal_connections(&connections.0, kid, &key["jwk"])?;
    }
    if !opts.env.is_empty() {
        body["env"] = Value::Array(
            opts.env
                .iter()
                .map(|(k, v)| json!({ "key": k, "value": v, "kind": "variable" }))
                .collect(),
        );
    }
    Ok(body)
}

/// Prints the build log as it grows and each phase as it moves, until the deploy ends.
async fn follow_deploy(api: &mut Api, deploy_id: &str) -> Result<Value, BlokError> {
    let deadline = Instant::now() + DEPLOY_TIMEOUT;
    let mut log_from = 0_u64;
    let mut seen = String::new();
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(3)).await;
        let d = api
            .get(&format!("/v1/deploys/{deploy_id}"), "read the deploy")
            .await?;
        let status = d["status"].as_str().unwrap_or_default().to_owned();
        if status == "building"
            && let Ok(chunk) = api
                .get(
                    &format!("/v1/deploys/{deploy_id}/logs?after={log_from}"),
                    "read the build log",
                )
                .await
        {
            eprint!("{}", chunk["text"].as_str().unwrap_or_default());
            log_from = chunk["next"].as_u64().unwrap_or(log_from);
        }
        if status != seen {
            eprintln!("blok cloud: deploy {status}");
            seen = status.clone();
        }
        if ["live", "staged", "failed", "superseded"].contains(&status.as_str()) {
            return Ok(d);
        }
    }
    Err(cloud_error("the deploy did not finish within 25 minutes"))
}

// ---- run ----------------------------------------------------------------------------------

/// How long `blokctl cloud run` follows a command (the panel stops it at 30 minutes).
const RUN_TIMEOUT: Duration = Duration::from_mins(31);

/// The panel's id of the project named `app` (its name or slug).
pub(crate) async fn project_id(api: &mut Api, app: &str) -> Result<String, BlokError> {
    let list = api.get("/v1/projects", "list the projects").await?;
    let found = list["projects"].as_array().and_then(|projects| {
        projects
            .iter()
            .find(|p| p["name"].as_str() == Some(app) || p["slug"].as_str() == Some(app))
    });
    found
        .and_then(|p| p["id"].as_str())
        .map(str::to_owned)
        .ok_or_else(|| {
            cloud_error(format!("no project named {app} in the panel")).with_remediation(
                "deploy it first with `blokctl cloud deploy`, or pass its name as the first argument",
            )
        })
}

/// Runs `argv` (`blokctl migrate status`, `blokctl run <workflow>`, ...) once against the
/// published app, with its image, secrets and variables, and prints its output as it comes.
pub async fn cmd_cloud_run(app: &str, argv: &[String]) -> Result<String, BlokError> {
    let mut api = Api::signed_in().await?;
    let id = project_id(&mut api, app).await?;
    let started = api
        .post(
            &format!("/v1/projects/{id}/commands"),
            &json!({ "argv": argv }),
            "start the command",
        )
        .await?;
    let command = started["id"].as_str().unwrap_or_default().to_owned();
    eprintln!("blok cloud: running `{}` on {app}", argv.join(" "));
    let status = follow_command(&mut api, &id, &command).await?;
    if status == "succeeded" {
        return Ok(String::new());
    }
    Err(
        cloud_error(format!("the command {status}")).with_remediation(format!(
            "its output is above; the panel keeps it: {}/projects/{id}",
            api.session.url
        )),
    )
}

/// Prints the command's new console lines every 2 s until it ends; answers its last status.
async fn follow_command(api: &mut Api, id: &str, command: &str) -> Result<String, BlokError> {
    let deadline = Instant::now() + RUN_TIMEOUT;
    let mut after = String::new();
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let read = api
            .get(
                &format!("/v1/projects/{id}/commands/{command}?after={after}"),
                "read the command",
            )
            .await?;
        for line in read["lines"].as_array().into_iter().flatten() {
            println!("{}", line["text"].as_str().unwrap_or_default());
        }
        after = read["next"].as_str().unwrap_or(&after).to_owned();
        let status = read["status"].as_str().unwrap_or("running");
        if status != "running" {
            return Ok(status.to_owned());
        }
    }
    Err(cloud_error("the command did not finish within 31 minutes"))
}

// ---- logs ---------------------------------------------------------------------------------

/// Hands `print` the app's console lines from the panel, then the new ones every 3 s with `follow`.
pub(crate) async fn print_logs(
    api: &mut Api,
    app: &str,
    follow: bool,
    mut print: impl FnMut(&str),
) -> Result<(), BlokError> {
    let id = project_id(api, app).await?;
    let mut after = String::new();
    let mut asked = false;
    loop {
        let read = api
            .get(
                &format!("/v1/projects/{id}/logs?after={after}"),
                "read the logs",
            )
            .await?;
        for line in read["lines"].as_array().into_iter().flatten() {
            print(line["text"].as_str().unwrap_or_default());
        }
        after = read["next"].as_str().unwrap_or(&after).to_owned();
        // On servers of your own the lines come when their agents are asked.
        let ask = read["request"].as_bool().unwrap_or(false);
        if ask {
            api.post(
                &format!("/v1/projects/{id}/logs/request"),
                &json!({}),
                "ask the servers for the logs",
            )
            .await?;
        }
        if !follow && (!ask || asked) {
            return Ok(());
        }
        asked |= ask;
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
}

// ---- e2 envelopes -------------------------------------------------------------------------

/// Seals one secret for the panel's P-256 key: `e2.<kid>.<epk>.<iv>.<ciphertext+tag>`.
pub fn seal_e2(value: &str, kid: &str, jwk: &Value) -> Result<String, BlokError> {
    let coord = |k: &str| {
        jwk[k]
            .as_str()
            .and_then(|v| B64.decode(v).ok())
            .filter(|b| b.len() == 32)
            .ok_or_else(|| cloud_error(format!("the panel's CLI key has no valid {k}")))
    };
    let mut server = vec![4_u8];
    server.extend(coord("x")?);
    server.extend(coord("y")?);
    let rng = SystemRandom::new();
    let fail = |_| cloud_error("seal a secret");
    let eph =
        agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).map_err(fail)?;
    let epk = eph.compute_public_key().map_err(fail)?;
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, server);
    let key = agreement::agree_ephemeral(eph, &peer, |shared| {
        hkdf::Salt::new(hkdf::HKDF_SHA256, &[])
            .extract(shared)
            .expand(&[E2_INFO], &aead::AES_256_GCM)
            .map(aead::UnboundKey::from)
    })
    .map_err(fail)?
    .map_err(fail)?;
    let mut iv = [0_u8; 12];
    rng.fill(&mut iv).map_err(fail)?;
    let mut buf = value.as_bytes().to_vec();
    aead::LessSafeKey::new(key)
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(iv),
            aead::Aad::empty(),
            &mut buf,
        )
        .map_err(fail)?;
    Ok(format!(
        "e2.{kid}.{}.{}.{}",
        B64.encode(epk.as_ref()),
        B64.encode(iv),
        B64.encode(&buf)
    ))
}

/// The connections file (`{ name: { field: value } }`) with every field value sealed.
pub fn seal_connections(compact: &str, kid: &str, jwk: &Value) -> Result<Value, BlokError> {
    let doc: Map<String, Value> =
        serde_json::from_str(compact).map_err(|e| cloud_error(format!("connections: {e}")))?;
    let mut out = Map::new();
    for (name, fields) in doc {
        let Value::Object(fields) = fields else {
            return Err(cloud_error(format!(
                "connection {name} is not an object of fields"
            )));
        };
        let mut sealed = Map::new();
        for (field, value) in fields {
            let text = match value {
                Value::String(s) => s,
                other => other.to_string(),
            };
            sealed.insert(field, Value::String(seal_e2(&text, kid, jwk)?));
        }
        out.insert(name, Value::Object(sealed));
    }
    Ok(Value::Object(out))
}

// ---- the build context --------------------------------------------------------------------

/// Whether a project file stays out of the upload: secrets, VCS data, dependencies, builds.
pub fn skipped(rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    if parts.iter().any(|p| SKIP_DIRS.contains(p)) {
        return true;
    }
    let name = parts.last().copied().unwrap_or_default();
    if crate::commands::cloud_pack::macos_junk(name) {
        return true;
    }
    if name == ".env" || name.starts_with(".env.") || name.ends_with(".secret.json") {
        return true;
    }
    rel.starts_with(".blok/build/")
        || rel.starts_with(".blok/vm/")
        || rel.starts_with(".blok/drafts/")
        || (rel.starts_with(".blok/") && name.contains(".sqlite"))
}

/// The files to upload: what git tracks or would track (gitignore applies), else every file.
fn context_files(dir: &Path) -> Result<Vec<String>, BlokError> {
    let listed = Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .current_dir(dir)
        .output()
        .ok()
        .filter(|o| o.status.success());
    let files: Vec<String> = match listed {
        Some(out) => String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|p| !p.is_empty() && dir.join(p).is_file())
            .map(ToOwned::to_owned)
            .collect(),
        None => walk(dir, dir)?,
    };
    let mut files: Vec<String> = files.into_iter().filter(|p| !skipped(p)).collect();
    files.sort();
    files.dedup();
    Ok(files)
}

fn walk(root: &Path, dir: &Path) -> Result<Vec<String>, BlokError> {
    let mut out = Vec::new();
    let entries =
        std::fs::read_dir(dir).map_err(|e| cli_io(&format!("read {}", dir.display()), &e))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() && !skipped(&format!("{rel}/x")) {
            out.extend(walk(root, &path)?);
        } else if kind.is_file() {
            out.push(rel);
        }
    }
    Ok(out)
}

/// The files a deploy uploads; refused without a Dockerfile among them.
fn upload_files(dir: &Path) -> Result<Vec<String>, BlokError> {
    let files = context_files(dir)?;
    if !files.iter().any(|f| f == "Dockerfile") {
        return Err(cloud_error("the project has no Dockerfile to build"));
    }
    Ok(files)
}

/// What the panel would detect in a repository, from the folder: the Postgres extensions the
/// migrations create (the database step allows them), the crons (its clock wakes a Hibernate app
/// for each, CLOUD-246), and the base image to build on.
pub fn detection(dir: &Path, base_image: &str) -> Value {
    let mut extensions: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir.join("migrations")) {
        for entry in entries.flatten() {
            let text = std::fs::read_to_string(entry.path())
                .unwrap_or_default()
                .to_lowercase();
            for line in text.lines() {
                let Some(rest) = line.trim().strip_prefix("create extension") else {
                    continue;
                };
                let rest = rest.trim().trim_start_matches("if not exists").trim();
                let name: String = rest
                    .trim_matches('"')
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                    .collect();
                if !name.is_empty() {
                    extensions.push(name);
                }
            }
        }
    }
    extensions.sort();
    extensions.dedup();
    let migrations = std::fs::read_dir(dir.join("migrations")).map_or(0, |d| {
        d.flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "sql"))
            .count()
    });
    let loaded = crate::project::load_project_units(dir);
    // Facts of an app that did not load would say it needs nothing: the panel gets none instead.
    let facts = loaded.as_ref().ok().map(|p| execution_facts(dir, p));
    let project = loaded.unwrap_or_else(|err| {
        eprintln!(
            "blok cloud: the panel will not know this app's crons, brokers and connections: {}",
            err.message
        );
        crate::project::LoadedProject::default()
    });
    let (crons, stream_sources) = triggers(&project);
    let polled_sources = polled_sources(&project);
    let (connections, accounts) = super::cloud_declared::declared(dir, &project);
    json!({
        "extensions": extensions,
        "migrations": migrations,
        "crons": crons,
        "stream_sources": stream_sources,
        "polled_sources": polled_sources,
        "execution_facts": facts,
        "connections": connections,
        "accounts": accounts,
        "base_image": base_image,
        "source": "cli",
    })
}

/// What the panel recommends an execution mode from (BLOK-687), as its own detection counts it for
/// a repository: the rule itself stays in the panel, so an older `blokctl` follows a newer one.
fn execution_facts(dir: &Path, project: &crate::project::LoadedProject) -> Value {
    let profile = super::runtime_profile::profile(dir, project);
    let triggers = project
        .workflows
        .iter()
        .filter_map(|(_, wf)| wf.trigger.as_ref());
    let queues = triggers.filter_map(|t| t.queue.as_ref());
    let consumers: usize = queues.map(|q| q.concurrency.unwrap_or(1).max(1)).sum();
    json!({
        "http": profile.triggers.http,
        "mcp": profile.triggers.mcp,
        "queue": profile.triggers.queue,
        "queue_consumers": consumers,
        "min_cron_seconds": profile.min_cron_interval_seconds,
        "realtime": profile.realtime,
    })
}

/// What the panel must know of the app's triggers, as its own detection lists them: each cron
/// workflow (`{ id, schedule, timezone }`), and the streams a broker feeds (CLOUD-299), which need a process
/// that is always up: the panel refuses Hibernate for them.
fn triggers(project: &crate::project::LoadedProject) -> (Vec<Value>, Vec<String>) {
    let mut crons: Vec<(String, Value)> = Vec::new();
    let mut sources: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (id, wf) in &project.workflows {
        let Some(trigger) = wf.trigger.as_ref() else {
            continue;
        };
        if let Some(cron) = &trigger.cron {
            let timezone = cron.timezone.as_deref().unwrap_or("UTC");
            let entry = json!({ "id": id, "schedule": cron.schedule, "timezone": timezone });
            crons.push((id.clone(), entry));
        }
        if let Some(stream) = trigger.stream.as_ref().filter(|s| s.source.is_some()) {
            sources.insert(stream.name.clone());
        }
    }
    crons.sort_by(|a, b| a.0.cmp(&b.0));
    let crons = crons.into_iter().map(|(_, entry)| entry).collect();
    (crons, sources.into_iter().collect())
}

/// The streams among those whose source says when to call it again: the app may sleep until then
/// (BLOK-472).
fn polled_sources(project: &crate::project::LoadedProject) -> std::collections::BTreeSet<&str> {
    let streams = project.workflows.iter().filter_map(|(_, wf)| {
        let stream = wf.trigger.as_ref()?.stream.as_ref()?;
        let contract = project.contracts.get(&stream.source.as_ref()?.node)?;
        contract.is_polled_source().then_some(stream.name.as_str())
    });
    streams.collect()
}

/// `owner/name` of a GitHub remote URL (https, ssh or scp-like), else None.
pub fn github_repo(remote: &str) -> Option<String> {
    let rest = remote
        .trim()
        .strip_prefix("https://github.com/")
        .or_else(|| remote.trim().strip_prefix("git@github.com:"))
        .or_else(|| remote.trim().strip_prefix("ssh://git@github.com/"))?;
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let mut parts = rest.split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    let ok = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    (parts.next().is_none() && ok(owner) && ok(name)).then(|| format!("{owner}/{name}"))
}

/// The GitHub repository, default branch and folder of a checkout, so the panel links the
/// project to it (Vercel's Git integration): every push to that branch then deploys it.
pub fn git_link(dir: &Path) -> Value {
    let run = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    let Some(repo) = run(&["remote", "get-url", "origin"])
        .as_deref()
        .and_then(github_repo)
    else {
        return Value::Null;
    };
    let branch = run(&["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
        .and_then(|b| b.strip_prefix("origin/").map(str::to_owned))
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| "main".to_owned());
    let root = run(&["rev-parse", "--show-prefix"]).unwrap_or_default();
    json!({ "repo": repo, "branch": branch, "root_dir": root.trim_end_matches('/') })
}

/// The commit and its subject, when the folder is a git checkout.
pub fn git_head(dir: &Path) -> (Option<String>, Option<String>) {
    let run = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    (
        run(&["rev-parse", "HEAD"]),
        run(&["log", "-1", "--format=%s"]),
    )
}

#[cfg(test)]
#[path = "cloud_upload_tests.rs"]
mod upload_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_staged_deploy_ends_well_and_says_it_is_not_live() {
        let panel = "https://panel/deploys/dep_1";
        let staged = deploy_outcome(&json!({ "status": "staged" }), "shop", 40, panel);
        let text = staged.unwrap_or_else(|e| panic!("staged is no failure: {e}"));
        assert!(text.contains("not live") && text.contains(panel), "{text}");
        assert!(deploy_outcome(&json!({ "status": "superseded" }), "shop", 40, panel).is_err());
    }

    #[test]
    fn a_deploy_says_when_its_plan_contradicts_its_triggers() {
        let panel = "https://panel/deploys/dep_1";
        let execution = json!({ "warnings": ["plan Hibernate, but this app is better split"] });
        for status in ["live", "staged"] {
            let done = json!({ "status": status, "execution": execution });
            let text = deploy_outcome(&done, "shop", 40, panel).unwrap_or_default();
            assert!(
                text.ends_with("  Note:  plan Hibernate, but this app is better split\n"),
                "{text}"
            );
            let plain = json!({ "status": status, "execution": null });
            let text = deploy_outcome(&plain, "shop", 40, panel).unwrap_or_default();
            assert!(!text.is_empty() && !text.contains("Note:"), "{text}");
        }
    }

    #[test]
    fn says_why_a_deploy_stopped() {
        let done = json!({ "n": 1, "status": "failed", "failed_step": "database", "phases": [
            { "name": "build", "error": null },
            { "name": "database", "error": "Connect a database first." },
        ] });
        assert_eq!(
            deploy_failure(&done),
            "deploy #1 failed at database: Connect a database first."
        );
        let old = json!({ "n": 2, "status": "canceled" });
        assert_eq!(deploy_failure(&old), "deploy #2 canceled");
    }

    #[test]
    fn reads_github_remotes() {
        for url in [
            "https://github.com/well-prado/blok-forge.git",
            "https://github.com/well-prado/blok-forge",
            "git@github.com:well-prado/blok-forge.git",
            "ssh://git@github.com/well-prado/blok-forge.git",
        ] {
            assert_eq!(
                github_repo(url).as_deref(),
                Some("well-prado/blok-forge"),
                "{url}"
            );
        }
        for url in [
            "https://gitlab.com/a/b.git",
            "https://github.com/a",
            "https://github.com/a/b/c",
            "",
        ] {
            assert_eq!(github_repo(url), None, "{url}");
        }
    }

    #[test]
    fn a_region_is_sent_only_when_asked_for() {
        let dir = std::env::temp_dir();
        let mut opts = ApiDeploy {
            app: "shop",
            plan: "hibernate",
            region: None,
            team: None,
            base_image: "blokctl",
            connections: None,
            env: &[],
            service: None,
            database: None,
        };
        // A project that lives elsewhere refuses any region but its own.
        assert_eq!(link_body(&dir, &opts).get("region"), None);
        opts.region = Some("us-east1");
        assert_eq!(link_body(&dir, &opts)["region"], "us-east1");
    }

    #[test]
    fn a_team_is_sent_when_asked_for_and_a_panel_that_ignores_it_stops_the_deploy() {
        let dir = std::env::temp_dir();
        let mut opts = ApiDeploy {
            app: "shop",
            plan: "hibernate",
            region: None,
            team: None,
            base_image: "blokctl",
            connections: None,
            env: &[],
            service: None,
            database: None,
        };
        let old_panel = json!({ "project_id": "prj_1", "slug": "shop" });
        assert_eq!(link_body(&dir, &opts).get("team"), None);
        assert!(team_was_read(&old_panel, &opts).is_ok());
        opts.team = Some("Acme");
        assert_eq!(link_body(&dir, &opts)["team"], "Acme");
        assert!(team_was_read(&old_panel, &opts).is_err());
        let panel = json!({ "project_id": "prj_1", "slug": "shop", "team_id": "team_acme" });
        assert!(team_was_read(&panel, &opts).is_ok());
    }

    #[test]
    fn a_missing_database_is_asked_about_unless_one_was_chosen() {
        let dir = std::env::temp_dir();
        let neon = DatabaseChoice::from_flags(Some(cloud_database::DatabaseKind::Neon), None);
        let neon = neon.unwrap().unwrap();
        let mut opts = ApiDeploy {
            app: "shop",
            plan: "hibernate",
            region: None,
            team: None,
            base_image: "blokctl",
            connections: None,
            env: &[],
            service: None,
            database: None,
        };
        assert_eq!(link_body(&dir, &opts)["check_database"], true);
        opts.database = Some(&neon);
        assert_eq!(link_body(&dir, &opts).get("check_database"), None);
    }

    #[test]
    fn uploads_leave_out_secrets_dependencies_and_builds() {
        for rel in [
            ".blok/connections.secret.json",
            ".blok/connections.cloud.secret.json",
            ".env",
            ".env.local",
            "web/node_modules/x/index.js",
            "target/release/blokctl",
            ".git/config",
            ".blok/dev.sqlite",
            ".blok/build/go/app",
        ] {
            assert!(skipped(rel), "{rel} must stay out");
        }
        for rel in [
            "Dockerfile",
            "blok.json",
            "nodes/v1/a/a.ts",
            ".blok/project-workflow.schema.json",
            "web/src/env.ts",
        ] {
            assert!(!skipped(rel), "{rel} must go up");
        }
    }

    #[test]
    fn e2_envelopes_have_the_panels_shape_and_differ_each_time() {
        // A fixed P-256 public key (the generator point): only the shape is checked here; the
        // control plane's tests open envelopes made by this code (tests/core/envelope.test.ts).
        let jwk = json!({
            "kty": "EC", "crv": "P-256",
            "x": "axfR8uEsQkf4vOblY6RA8ncDfYEt6zOg9KE5RdiYwpY",
            "y": "T-NC4v4af5uO5-tKfA-eFivOM1drMV7Oy7ZAaDe_UfU"
        });
        let a = seal_e2("secret", "kid1", &jwk).unwrap_or_default();
        let b = seal_e2("secret", "kid1", &jwk).unwrap_or_default();
        let parts: Vec<&str> = a.split('.').collect();
        assert_eq!(parts.len(), 5);
        assert_eq!(parts[..2], ["e2", "kid1"]);
        assert_eq!(B64.decode(parts[2]).map_or(0, |k| k.len()), 65);
        assert_eq!(B64.decode(parts[3]).map_or(0, |k| k.len()), 12);
        assert_eq!(
            B64.decode(parts[4]).map_or(0, |k| k.len()),
            "secret".len() + 16
        );
        assert_ne!(a, b);
        assert!(!a.contains("secret"));
        assert!(seal_e2("x", "k", &json!({ "x": "short" })).is_err());
    }

    #[test]
    fn detection_reads_the_extensions_migrations_create() {
        let dir = std::env::temp_dir().join(format!("blokctl-detect-{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("migrations"));
        let _ = std::fs::write(
            dir.join("migrations/0001_init.sql"),
            "CREATE EXTENSION IF NOT EXISTS \"pgcrypto\";\ncreate extension vector;\nCREATE TABLE t (id int);\n",
        );
        let d = detection(&dir, "img:1");
        assert_eq!(d["extensions"], json!(["pgcrypto", "vector"]));
        assert_eq!(d["migrations"], json!(1));
        assert_eq!(d["base_image"], json!("img:1"));
        assert_eq!(d["crons"], json!([]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detection_lists_the_crons_and_the_streams_a_broker_feeds() {
        let dir = std::env::temp_dir().join(format!("blokctl-crons-{}", std::process::id()));
        let trigger = |name: &str, trigger: Value| {
            let folder = dir.join(format!("workflows/v1/{name}"));
            let _ = std::fs::create_dir_all(&folder);
            let wf = json!({ "name": name, "version": "1.0.0", "trigger": trigger, "steps": [] });
            let _ = std::fs::write(folder.join(format!("{name}.json")), wf.to_string());
        };
        trigger(
            "nightly",
            json!({ "cron": { "schedule": "0 3 * * *", "timezone": "America/Sao_Paulo" } }),
        );
        trigger("hourly", json!({ "cron": { "schedule": "5 * * * *" } }));
        trigger(
            "ping",
            json!({ "http": { "method": "GET", "path": "/ping" } }),
        );
        trigger(
            "orders",
            json!({ "stream": { "name": "orders", "group": "g", "source": { "node": "rabbitmq/listen@1" } } }),
        );
        trigger("own", json!({ "stream": { "name": "own", "group": "g" } }));
        trigger(
            "news",
            json!({ "stream": { "name": "news", "group": "g", "source": { "node": "feed/listen@1" } } }),
        );
        let feed = json!({
            "id": "feed/listen@1", "effects": ["stream.source"], "input": { "type": "object" },
            "output": { "type": "object", "properties": { "nextAt": { "type": "integer" } } }
        });
        let _ = std::fs::create_dir_all(dir.join("nodes/v1/feed"));
        let _ = std::fs::write(
            dir.join("nodes/v1/feed/feed.contract.json"),
            feed.to_string(),
        );
        let _ = std::fs::write(dir.join("blok.json"), r#"{ "name": "x", "blok": "3.0.0" }"#);
        let found = detection(&dir, "img:1");
        assert_eq!(found["stream_sources"], json!(["news", "orders"]));
        assert_eq!(found["polled_sources"], json!(["news"]));
        assert_eq!(
            found["crons"],
            json!([
                { "id": "workflows/hourly@1", "schedule": "5 * * * *", "timezone": "UTC" },
                { "id": "workflows/nightly@1", "schedule": "0 3 * * *", "timezone": "America/Sao_Paulo" },
            ])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detection_sends_the_facts_an_execution_mode_is_recommended_from() {
        let dir = std::env::temp_dir().join(format!("blokctl-facts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let write = |rel: &str, text: &str| {
            let path = dir.join(rel);
            let _ = std::fs::create_dir_all(path.parent().unwrap_or(&dir));
            let _ = std::fs::write(path, text);
        };
        let trigger = |name: &str, trigger: Value| {
            let wf = json!({ "name": name, "version": "1.0.0", "trigger": trigger, "steps": [] });
            write(&format!("workflows/v1/{name}/{name}.json"), &wf.to_string());
        };
        write("blok.json", r#"{ "name": "x", "blok": "3.0.0" }"#);
        write("public/assets/built.js", "/__blok/realtime/ws");
        trigger(
            "ping",
            json!({ "http": { "method": "GET", "path": "/ping" } }),
        );
        trigger("tool", json!({ "mcp": { "description": "a tool" } }));
        trigger(
            "mail",
            json!({ "queue": { "name": "mail", "concurrency": 3 } }),
        );
        trigger("jobs", json!({ "queue": { "name": "jobs" } }));
        trigger("tick", json!({ "cron": { "schedule": "*/10 * * * *" } }));
        let mut facts = json!({
            "http": 1, "mcp": 1, "queue": 2, "queue_consumers": 4,
            "min_cron_seconds": 600, "realtime": false,
        });
        assert_eq!(detection(&dir, "img:1")["execution_facts"], facts);
        write(
            "public/live.js",
            "new WebSocket('/__blok/realtime/ws/room')",
        );
        facts["realtime"] = json!(true);
        assert_eq!(detection(&dir, "img:1")["execution_facts"], facts);
        // A folder that does not load says nothing, not that the app needs nothing.
        write("workflows/v1/ping/ping.json", "{");
        assert_eq!(detection(&dir, "img:1")["execution_facts"], Value::Null);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
