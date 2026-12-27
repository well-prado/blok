//! What this needs of GitHub's REST API. No `git`: the image of an app has none, and a commit made
//! here holds exactly the files somebody changed.

use std::io::{Seek, SeekFrom, Write};
use std::sync::Arc;
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::{SecretReader, SecretStore};
use reqwest::{Method, StatusCode, Url};
use serde_json::{Value, json};

use super::{Where, refuse};

const NODE: &str = "studio/git@1";
const TIMEOUT: Duration = Duration::from_secs(30);
/// A project's repository larger than this, zipped, is not read.
pub(super) const ZIP_MOST: u64 = 256 * 1024 * 1024;
/// Nothing asked of GitHub but that is so large, unless somebody made it so.
const ANSWER_MOST: usize = 16 * 1024 * 1024;

pub(super) struct GitHub {
    client: reqwest::Client,
    at: Arc<Where>,
    secrets: Arc<dyn SecretStore>,
}

/// A branch's last commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Tip {
    pub commit: String,
    pub tree: String,
    pub protected: bool,
}

/// A commit to be made.
pub(super) struct NewCommit<'a> {
    pub tree: &'a str,
    pub parents: &'a [&'a str],
    pub message: &'a str,
    pub who: &'a str,
}

/// What GitHub said to something it may refuse.
pub(super) struct Said {
    pub status: StatusCode,
    pub body: Value,
}

impl Said {
    fn message(&self) -> String {
        let mut said = self.body["message"].as_str().unwrap_or("").to_owned();
        let more = self.body["errors"].as_array().into_iter().flatten();
        for error in more.filter_map(|e| e["message"].as_str().or_else(|| e.as_str())) {
            said = format!("{said} {error}");
        }
        said
    }

    /// A rule of the repository stopped it: a protected branch, a ruleset.
    pub(super) fn is_protected(&self) -> bool {
        let said = self.message().to_lowercase();
        ["protected branch", "rule violation", "required status"]
            .iter()
            .any(|words| said.contains(words))
    }
}

impl GitHub {
    pub(super) fn new(at: Arc<Where>, secrets: Arc<dyn SecretStore>) -> Result<Self, BlokError> {
        let client = blok_server::with_extra_roots(reqwest::Client::builder())
            .timeout(TIMEOUT)
            .user_agent("blok-studio")
            .build()
            .map_err(|e| BlokError::unexpected(format!("No HTTP client: {e}"), NODE))?;
        Ok(Self {
            client,
            at,
            secrets,
        })
    }

    /// Read at each use, so a changed token is taken without a restart.
    async fn token(&self) -> Result<String, BlokError> {
        let reader = SecretReader {
            node: NODE.to_owned(),
            ..SecretReader::default()
        };
        let name = &self.at.connection;
        let fields = self.secrets.resolve_for_step(name, &reader).await?;
        let token = fields.and_then(|mut fields| {
            let token = fields.remove("token");
            token.or_else(|| fields.remove("accessToken"))
        });
        token.filter(|t| !t.trim().is_empty()).ok_or_else(|| {
            let why = format!(
                "There is no token for {} in {}. Give it one that may write the repository's contents and pull requests.",
                self.at.repository, self.at.kept_in
            );
            refuse("git_not_connected", ErrorCategory::Configuration, why)
        })
    }

    /// An address in the repository, each part of `path` encoded.
    fn url(&self, path: &str, query: &[(&str, &str)]) -> Result<Url, BlokError> {
        let bad = |why: String| refuse("git_address", ErrorCategory::Configuration, why);
        let mut url = Url::parse(&self.at.api).map_err(|e| bad(e.to_string()))?;
        if let Ok(mut parts) = url.path_segments_mut() {
            parts.pop_if_empty().push("repos");
            let path = format!("{}/{path}", self.at.repository);
            parts.extend(path.split('/').filter(|part| !part.is_empty()));
        }
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(url)
    }

    async fn send(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
    ) -> Result<reqwest::Response, BlokError> {
        let mut ask = self.client.request(method, url);
        ask = ask.bearer_auth(self.token().await?.trim());
        ask = ask.header("Accept", "application/vnd.github+json");
        ask = ask.header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(body) = body {
            ask = ask.json(body);
        }
        ask.send().await.map_err(|e| away(&e))
    }

    /// Any answer that is not about the token, the limit or GitHub itself.
    async fn ask(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Said, BlokError> {
        let mut answer = self.send(method, self.url(path, query)?, body).await?;
        self.opened(&answer)?;
        let status = answer.status();
        let mut body = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(|e| away(&e))? {
            if body.len() + chunk.len() > ANSWER_MOST {
                let why = "GitHub's answer is over 16 MB.".to_owned();
                return Err(refuse("git_too_large", ErrorCategory::Validation, why));
            }
            body.extend_from_slice(&chunk);
        }
        let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
        Ok(Said { status, body })
    }

    fn opened(&self, answer: &reqwest::Response) -> Result<(), BlokError> {
        let status = answer.status();
        let left = answer.headers().get("x-ratelimit-remaining");
        let spent = left.is_some_and(|left| left == "0") && !status.is_success();
        if spent || status == StatusCode::TOO_MANY_REQUESTS {
            let why = "GitHub takes no more requests with this token for now. Try again in a few minutes.";
            return Err(refuse("rate_limited", ErrorCategory::RateLimit, why.into()));
        }
        if status == StatusCode::UNAUTHORIZED {
            let why = format!(
                "GitHub refused the token of {}. It may have ended: put a new one there.",
                self.at.kept_in
            );
            return Err(refuse(
                "git_not_connected",
                ErrorCategory::Configuration,
                why,
            ));
        }
        if status.is_server_error() {
            let why = format!("GitHub answered {status}. Nothing is lost: try again soon.");
            return Err(refuse("git_away", ErrorCategory::Dependency, why));
        }
        Ok(())
    }

    /// The body of a 2xx; anything else as an error that says what was asked.
    pub(super) fn done(&self, said: Said, what: &str) -> Result<Value, BlokError> {
        if said.status.is_success() {
            return Ok(said.body);
        }
        let repository = &self.at.repository;
        let hint = match said.status {
            StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => format!(
                " Check that the token of {} may write {repository}.",
                self.at.kept_in
            ),
            _ => String::new(),
        };
        let why = format!(
            "GitHub did not {what} in {repository} ({}): {}.{hint}",
            said.status.as_u16(),
            said.message().trim_end_matches('.')
        );
        Err(refuse("git_refused", ErrorCategory::Dependency, why))
    }

    pub(super) async fn get(
        &self,
        path: &str,
        query: &[(&str, &str)],
        what: &str,
    ) -> Result<Value, BlokError> {
        let said = self.ask(Method::GET, path, query, None).await?;
        self.done(said, what)
    }

    /// The same, `None` where the token may not look or there is nothing.
    pub(super) async fn maybe(&self, path: &str) -> Result<Option<Value>, BlokError> {
        let query = [("per_page", "100")];
        let said = self.ask(Method::GET, path, &query, None).await?;
        Ok(said.status.is_success().then_some(said.body))
    }

    pub(super) async fn write(
        &self,
        method: Method,
        path: &str,
        body: &Value,
    ) -> Result<Said, BlokError> {
        self.ask(method, path, &[], Some(body)).await
    }

    pub(super) async fn tip(&self, branch: &str) -> Result<Option<Tip>, BlokError> {
        let path = format!("branches/{branch}");
        let said = self.ask(Method::GET, &path, &[], None).await?;
        if said.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let body = self.done(said, "read a branch")?;
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let read = || {
            Some(Tip {
                commit: text(&body["commit"]["sha"])?,
                tree: text(&body["commit"]["commit"]["tree"]["sha"])?,
                protected: body["protected"] == true,
            })
        };
        read().map(Some).ok_or_else(|| strange("a branch"))
    }

    /// The whole repository at `commit`, zipped, in a file with no name.
    pub(super) async fn zip(&self, commit: &str) -> Result<std::fs::File, BlokError> {
        let url = self.url(&format!("zipball/{commit}"), &[])?;
        let mut answer = self.send(Method::GET, url, None).await?;
        self.opened(&answer)?;
        if !answer.status().is_success() {
            let status = answer.status();
            let said = Said {
                status,
                body: Value::Null,
            };
            return self
                .done(said, "send the files")
                .and(Err(strange("the files")));
        }
        let io = |e: std::io::Error| crate::project::cli_io("keep the repository's files", &e);
        let mut file = tempfile::tempfile().map_err(io)?;
        let mut size = 0;
        while let Some(chunk) = answer.chunk().await.map_err(|e| away(&e))? {
            size += chunk.len() as u64;
            if size > ZIP_MOST {
                let why = format!("{} is over 256 MB zipped.", self.at.repository);
                return Err(refuse("git_too_large", ErrorCategory::Validation, why));
            }
            file.write_all(&chunk).map_err(io)?;
        }
        file.seek(SeekFrom::Start(0)).map_err(io)?;
        Ok(file)
    }

    /// The text of the file `path`, from the top of the repository, at `commit`.
    pub(super) async fn text(&self, path: &str, commit: &str) -> Result<Option<String>, BlokError> {
        let query = [("ref", commit)];
        let path = format!("contents/{path}");
        let said = self.ask(Method::GET, &path, &query, None).await?;
        if said.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let body = self.done(said, "read a file")?;
        let packed: String = body["content"]
            .as_str()
            .unwrap_or_default()
            .split_whitespace()
            .collect();
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, packed);
        let text = bytes.ok().and_then(|bytes| String::from_utf8(bytes).ok());
        text.map(Some).ok_or_else(|| strange("a file"))
    }

    pub(super) async fn commit(&self, new: &NewCommit<'_>) -> Result<String, BlokError> {
        // The address is nobody's: a name is all a key has.
        let author = json!({ "name": new.who, "email": "studio@blok.invalid" });
        let body = json!({
            "message": new.message, "tree": new.tree, "parents": new.parents, "author": author,
        });
        let said = self.write(Method::POST, "git/commits", &body).await?;
        let made = self.done(said, "make a commit")?;
        sha(&made)
    }
}

pub(super) fn sha(body: &Value) -> Result<String, BlokError> {
    let sha = body["sha"].as_str().map(str::to_owned);
    sha.ok_or_else(|| strange("a commit"))
}

pub(super) fn strange(what: &str) -> BlokError {
    let why = format!("GitHub's answer does not read as {what}.");
    refuse("git_away", ErrorCategory::Dependency, why)
}

fn away(e: &reqwest::Error) -> BlokError {
    // Its text may hold the address of a download, which carries a token.
    let why = if e.is_timeout() {
        "GitHub took too long to answer."
    } else {
        "GitHub did not answer."
    };
    refuse("git_away", ErrorCategory::Dependency, why.to_owned())
}
