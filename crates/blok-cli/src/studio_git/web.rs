//! The requests to a Git server, with the token of the project's connection.

use std::sync::Arc;
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::releases::once_read;
use blok_engine::{SecretReader, SecretStore};
use blok_server::OutboundGuard;
use reqwest::redirect::Policy;
use reqwest::{Method, RequestBuilder, Response, StatusCode, Url};
use serde_json::Value;

use super::{NODE, Server, Where, refuse};

const TIMEOUT: Duration = Duration::from_secs(30);
/// Nothing asked of its API is so large, unless somebody made it so.
const ANSWER_MOST: usize = 8 * 1024 * 1024;
/// What that takes once read, whatever its text (BLOK-721).
const READ_MOST: usize = 32 * 1024 * 1024;
const HOPS_MOST: usize = 5;

pub(super) struct Web {
    client: reqwest::Client,
    /// What a panel's customer named is never inside this process's own network.
    guard: Option<OutboundGuard>,
    server: Server,
    pub label: &'static str,
    pub repository: String,
    connection: String,
    kept_in: String,
    secrets: Arc<dyn SecretStore>,
}

struct Access {
    token: String,
    /// Bitbucket: the email of the account whose API token it is.
    user: Option<String>,
}

/// What a server said to something it may refuse.
pub(super) struct Said {
    pub status: StatusCode,
    pub body: Value,
}

impl Said {
    /// Its words, whichever server they are of.
    pub(super) fn message(&self) -> String {
        let mut said = String::new();
        let mut add = |value: &Value| {
            let words = match value {
                Value::String(words) => words.clone(),
                Value::Array(_) | Value::Object(_) => value.to_string(),
                _ => return,
            };
            said.push_str(if said.is_empty() { "" } else { " " });
            said.push_str(&words);
        };
        let body = &self.body;
        add(&body["message"]);
        match &body["error"] {
            Value::Object(error) => {
                error.get("message").map(&mut add);
                error.get("detail").map(&mut add);
            }
            error => add(error),
        }
        for error in body["errors"].as_array().into_iter().flatten() {
            add(if error.is_string() {
                error
            } else {
                &error["message"]
            });
        }
        said.chars().take(600).collect()
    }

    /// A rule of the repository stopped it: a protected branch, a ruleset.
    pub(super) fn is_protected(&self) -> bool {
        let said = self.message().to_lowercase();
        ["protected branch", "rule violation", "required status"]
            .iter()
            .any(|words| said.contains(words))
    }
}

impl Web {
    pub(super) fn new(at: &Where, secrets: Arc<dyn SecretStore>) -> Result<Self, BlokError> {
        let guard = at.guarded.then(OutboundGuard::default);
        let client = blok_server::with_extra_roots(reqwest::Client::builder());
        // GitHub keeps the files elsewhere, and a repository that was renamed too. The token stays:
        // it goes to no other host.
        let follows = at.server == Server::GitHub;
        let checks = guard.clone();
        let hop = move |hop: reqwest::redirect::Attempt<'_>| {
            let refused = checks.as_ref().is_some_and(|guard| {
                hop.url().scheme() != "https" || guard.refuse_url(hop.url()).is_some()
            });
            if !follows || refused || hop.previous().len() > HOPS_MOST {
                return hop.stop();
            }
            hop.follow()
        };
        let mut client = client
            .timeout(TIMEOUT)
            .user_agent("blok-studio")
            .redirect(Policy::custom(hop));
        if let Some(pem) = &at.ca {
            client = blok_server::with_authority(client, pem).ok_or_else(|| {
                let why = "The certificate of the Git server's authority cannot be read.";
                refuse(
                    "invalid_studio_git",
                    ErrorCategory::Configuration,
                    why.to_owned(),
                )
            })?;
        }
        if let Some(guard) = &guard {
            client = blok_server::outbound::guarded(client, guard);
        }
        let client = client
            .build()
            .map_err(|e| BlokError::unexpected(format!("No HTTP client: {e}"), NODE))?;
        Ok(Self {
            client,
            guard,
            server: at.server,
            label: at.server.label(),
            repository: at.repository.clone(),
            connection: at.connection.clone(),
            kept_in: at.kept_in.clone(),
            secrets,
        })
    }

    /// Read at each use, so a changed token is taken without a restart.
    async fn access(&self) -> Result<Access, BlokError> {
        let reader = SecretReader {
            node: NODE.to_owned(),
            ..SecretReader::default()
        };
        let fields = self.secrets.resolve_for_step(&self.connection, &reader);
        let mut fields = fields.await?.unwrap_or_default();
        let user = fields.remove("user").filter(|user| !user.trim().is_empty());
        let token = fields.remove("token");
        let token = token.or_else(|| fields.remove("accessToken"));
        let token = token.unwrap_or_default().trim().to_owned();
        if token.is_empty() {
            let why = format!(
                "There is no token for {} in {}. Give it one that may write the repository's contents and pull requests.",
                self.repository, self.kept_in
            );
            return Err(refuse(
                "git_not_connected",
                ErrorCategory::Configuration,
                why,
            ));
        }
        Ok(Access { token, user })
    }

    fn ask(&self, method: Method, url: Url) -> Result<RequestBuilder, BlokError> {
        if let Some(guard) = &self.guard
            && guard.refuse_url(&url).is_some()
        {
            return Err(self.away_because("is in a private network, where Studio does not go."));
        }
        Ok(self.client.request(method, url))
    }

    /// A request to its API.
    pub(super) async fn api(&self, method: Method, url: Url) -> Result<RequestBuilder, BlokError> {
        let access = self.access().await?;
        let ask = self.ask(method, url)?;
        Ok(match access.user {
            Some(user) if self.server == Server::Bitbucket => {
                ask.basic_auth(user, Some(access.token))
            }
            _ => ask.bearer_auth(access.token),
        })
    }

    /// A request as `git` makes it.
    pub(super) async fn git(&self, method: Method, url: Url) -> Result<RequestBuilder, BlokError> {
        let access = self.access().await?;
        let ask = self.ask(method, url)?;
        let user = match (self.server, access.user) {
            (Server::Bitbucket, Some(_)) => "x-bitbucket-api-token-auth",
            (Server::Bitbucket, None) => "x-token-auth",
            (Server::GitLab, _) => "oauth2",
            _ => return Ok(ask.bearer_auth(access.token)),
        };
        Ok(ask.basic_auth(user, Some(access.token)))
    }

    /// Any answer that is not about the token, the limit or the server itself.
    pub(super) async fn send(&self, ask: RequestBuilder) -> Result<Response, BlokError> {
        self.opened(ask.send().await.map_err(|e| self.away(&e))?)
    }

    fn opened(&self, answer: Response) -> Result<Response, BlokError> {
        let (status, label) = (answer.status(), self.label);
        let left = answer.headers().get("x-ratelimit-remaining");
        let spent = left.is_some_and(|left| left == "0") && !status.is_success();
        if spent || status == StatusCode::TOO_MANY_REQUESTS {
            let why = format!(
                "{label} takes no more requests with this token for now. Try again in a few minutes."
            );
            return Err(refuse("rate_limited", ErrorCategory::RateLimit, why));
        }
        if status == StatusCode::UNAUTHORIZED {
            let why = format!(
                "{label} refused the token of {}. It may have ended: put a new one there.",
                self.kept_in
            );
            return Err(refuse(
                "git_not_connected",
                ErrorCategory::Configuration,
                why,
            ));
        }
        if status.is_redirection() {
            return Err(self.away_because(
                "answers that the repository is at another address. Connect it at the new one.",
            ));
        }
        if status.is_server_error() {
            return Err(self.away_because(&format!(
                "answered {status}. Nothing is lost: try again soon."
            )));
        }
        Ok(answer)
    }

    /// The body, of up to `most` bytes.
    pub(super) async fn body(
        &self,
        mut answer: Response,
        most: usize,
    ) -> Result<Vec<u8>, BlokError> {
        let mut body = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(|e| self.away(&e))? {
            if body.len() + chunk.len() > most {
                let why = format!("{}'s answer is over {} MB.", self.label, most / 1024 / 1024);
                return Err(refuse("git_too_large", ErrorCategory::Validation, why));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    pub(super) async fn said(&self, answer: Response) -> Result<Said, BlokError> {
        let status = answer.status();
        let body = self.body(answer, ANSWER_MOST).await?;
        let text = std::str::from_utf8(&body).unwrap_or_default();
        if once_read(text) > READ_MOST {
            let why = format!("{} answered more than Studio reads at once.", self.label);
            return Err(refuse("git_too_large", ErrorCategory::Validation, why));
        }
        let body = serde_json::from_str(text).unwrap_or(Value::Null);
        Ok(Said { status, body })
    }

    pub(super) async fn get(&self, url: Url, what: &str) -> Result<Value, BlokError> {
        let answer = self.send(self.api(Method::GET, url).await?).await?;
        self.done(self.said(answer).await?, what)
    }

    /// The same, `None` where the token may not look or there is nothing.
    pub(super) async fn maybe(&self, url: Url) -> Result<Option<Value>, BlokError> {
        let ask = self.api(Method::GET, url).await?;
        let answer = ask.send().await.map_err(|e| self.away(&e))?;
        let hidden = [
            StatusCode::UNAUTHORIZED,
            StatusCode::FORBIDDEN,
            StatusCode::NOT_FOUND,
        ];
        if hidden.contains(&answer.status()) {
            return Ok(None);
        }
        let answer = self.opened(answer)?;
        self.done(self.said(answer).await?, "answer").map(Some)
    }

    pub(super) async fn write(
        &self,
        method: Method,
        url: Url,
        body: &Value,
        what: &str,
    ) -> Result<Value, BlokError> {
        let ask = self.api(method, url).await?.json(body);
        let answer = self.send(ask).await?;
        self.done(self.said(answer).await?, what)
    }

    /// The body of a 2xx; anything else as an error that says what was asked.
    pub(super) fn done(&self, said: Said, what: &str) -> Result<Value, BlokError> {
        if said.status.is_success() {
            return Ok(said.body);
        }
        let number = said.status.as_u16();
        Err(self.not_done(what, Some(number), &said.message()))
    }

    /// Why `answer`, which is no 2xx, did not do `what`.
    pub(super) async fn no(&self, answer: Response, what: &str) -> BlokError {
        let status = answer.status().as_u16();
        let body = self.body(answer, 64 * 1024).await.unwrap_or_default();
        let text = String::from_utf8_lossy(&body);
        let said = Said {
            status: StatusCode::OK,
            body: (once_read(&text) <= READ_MOST)
                .then(|| serde_json::from_str(&text).ok())
                .flatten()
                .unwrap_or(Value::Null),
        };
        let mut why = said.message();
        // A page is for a browser.
        if why.is_empty() && !text.trim_start().starts_with('<') {
            why = text.split_whitespace().collect::<Vec<_>>().join(" ");
            why = why.chars().take(600).collect();
        }
        self.not_done(what, Some(status), &why)
    }

    /// Why the server refused `what`, in its own words.
    pub(super) fn refused(&self, what: &str, why: &str) -> BlokError {
        self.not_done(what, None, why)
    }

    fn not_done(&self, what: &str, status: Option<u16>, why: &str) -> BlokError {
        let hint = match status {
            Some(403 | 404) => format!(
                " Check that the token of {} may write {}.",
                self.kept_in, self.repository
            ),
            _ => String::new(),
        };
        let status = status.map_or_else(String::new, |status| format!(" ({status})"));
        let why = match why.trim().trim_end_matches('.') {
            "" => String::new(),
            why => format!(": {why}"),
        };
        let why = format!(
            "{} did not {what} in {}{status}{why}.{hint}",
            self.label, self.repository
        );
        refuse("git_refused", ErrorCategory::Dependency, why)
    }

    pub(super) fn strange(&self, what: &str) -> BlokError {
        self.away_because(&format!("gave an answer that does not read as {what}."))
    }

    fn away_because(&self, why: &str) -> BlokError {
        away_of(self.label, why)
    }

    pub(super) fn away(&self, e: &reqwest::Error) -> BlokError {
        // Its text may hold the address of a download, which carries a token.
        self.away_because(if e.is_timeout() {
            "took too long to answer."
        } else {
            "did not answer."
        })
    }
}

pub(super) fn away_of(label: &str, why: &str) -> BlokError {
    refuse(
        "git_away",
        ErrorCategory::Dependency,
        format!("{label} {why}"),
    )
}

/// `base` with `path` after it, each part encoded.
pub(super) fn under(base: &str, path: &str, query: &[(&str, &str)]) -> Result<Url, BlokError> {
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    under_parts(base, &parts, query)
}

/// The same with the parts apart: one may hold a `/`, which is encoded.
pub(super) fn under_parts(
    base: &str,
    path: &[&str],
    query: &[(&str, &str)],
) -> Result<Url, BlokError> {
    let bad = |why: String| refuse("git_address", ErrorCategory::Configuration, why);
    let mut url = Url::parse(base).map_err(|e| bad(e.to_string()))?;
    if let Ok(mut parts) = url.path_segments_mut() {
        parts.pop_if_empty().extend(path);
    }
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
    }
    Ok(url)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::studio_git::FromPanel;

    fn web(server: &str, url: &str, guarded: bool) -> Web {
        made(server, url, guarded, None).unwrap()
    }

    fn made(server: &str, url: &str, guarded: bool, ca: Option<&str>) -> Result<Web, BlokError> {
        let git = json!({ "server": server, "url": url, "repository": "ana/shop" });
        let mut at = Where::read(&serde_json::from_value(git).unwrap()).unwrap();
        at.guarded = guarded;
        at.ca = ca.map(str::to_owned);
        let token = Arc::new(blok_server::studio_api::gate::GitToken::default());
        token.set("a-token");
        Web::new(&at, Arc::new(FromPanel { token, user: None }))
    }

    #[test]
    fn an_authority_that_does_not_read_is_said_and_not_left_out() {
        let of = |ca| made("gitlab", "https://git.example.com", true, ca).err();
        assert_eq!(of(Some("nothing")).unwrap().code, "invalid_studio_git");
        assert!(of(None).is_none());
    }

    /// BLOK-721: a map takes hundreds of times the bytes it came in.
    #[tokio::test]
    async fn an_answer_that_would_fill_the_memory_is_refused_before_it_is_read() {
        let web = web("gitlab", "https://git.example.com", true);
        let said = async |body: String| {
            let answer = axum::http::Response::new(body);
            web.said(Response::from(answer)).await
        };
        let small = format!("[{}{{}}]", "{\"a\":1},".repeat(900_000));
        assert!(small.len() < ANSWER_MOST);
        let long = "x".repeat(ANSWER_MOST + 1);
        for body in [small, long] {
            assert_eq!(said(body).await.err().unwrap().code, "git_too_large");
        }
        // As many merge requests as a page has, each with a long text.
        let one = json!({ "iid": 1, "description": "x".repeat(20_000), "author": { "id": 1 } });
        let page = said(json!(vec![one; 100]).to_string()).await.unwrap();
        assert_eq!(page.body[99]["iid"], 1);
    }

    /// CLOUD-627: a panel's customer names their server, and it is never one beside Studio.
    #[tokio::test]
    async fn a_customers_server_is_not_in_studios_own_network() {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let here = format!("http://127.0.0.1:{}", socket.local_addr().unwrap().port());
        for url in [
            here.as_str(),
            "https://10.0.0.5:8443",
            "https://192.168.1.4",
            "https://169.254.169.254",
            "https://[::1]",
            "https://[::ffff:10.0.0.5]",
            "https://2130706433",
        ] {
            for server in ["gitlab", "bitbucket", "bitbucket_server"] {
                let at = Url::parse(&format!("{url}/x")).unwrap();
                let web = web(server, url, true);
                for ask in [
                    web.api(Method::GET, at.clone()).await,
                    web.git(Method::GET, at).await,
                ] {
                    let why = ask.err().unwrap();
                    assert!(why.message.contains("private network"), "{url}: {why:?}");
                }
            }
        }
        // By a name whose address is only known when it is asked.
        let own = web("gitlab", &here, true);
        let named = here.replace("127.0.0.1", "localhost");
        assert!(own.client.get(named).send().await.is_err());
        let nobody_came = socket.accept();
        let waited = tokio::time::timeout(Duration::from_millis(200), nobody_came).await;
        assert!(waited.is_err());

        // A person's own Studio reaches the server of their network.
        let at = Url::parse("https://10.0.0.5/x").unwrap();
        let own = web("gitlab", "https://10.0.0.5", false);
        assert!(own.api(Method::GET, at).await.is_ok());
    }
}
