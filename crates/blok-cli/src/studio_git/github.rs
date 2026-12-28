//! What this needs of GitHub's REST API. No `git`: the image of an app has none, and a commit made
//! here holds exactly the files somebody changed.

use std::io::{Seek, SeekFrom, Write};
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::SecretStore;
use reqwest::{Method, StatusCode, Url};
use serde_json::{Value, json};

use super::host::{FileGap, Files, Gap, Host, Joined, Made, NewCommit, Pull, Tests, Tip};
use super::web::{Said, Web, under};
use super::{Where, branch_protected, refuse};

/// A project's repository larger than this, zipped, is not read.
pub(super) const ZIP_MOST: u64 = 256 * 1024 * 1024;

pub(super) struct GitHub {
    web: Web,
    at: Arc<Where>,
}

impl GitHub {
    pub(super) fn new(at: Arc<Where>, secrets: Arc<dyn SecretStore>) -> Result<Self, BlokError> {
        Ok(Self {
            web: Web::new(&at, secrets)?,
            at,
        })
    }

    /// An address in the repository, each part of `path` encoded.
    fn url(&self, path: &str, query: &[(&str, &str)]) -> Result<Url, BlokError> {
        let path = format!("repos/{}/{path}", self.at.repository);
        under(&self.at.api, &path, query)
    }

    async fn send(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
    ) -> Result<reqwest::Response, BlokError> {
        let mut ask = self.web.api(method, url).await?;
        ask = ask.header("Accept", "application/vnd.github+json");
        ask = ask.header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(body) = body {
            ask = ask.json(body);
        }
        self.web.send(ask).await
    }

    async fn ask(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Said, BlokError> {
        let answer = self.send(method, self.url(path, query)?, body).await?;
        self.web.said(answer).await
    }

    async fn get(
        &self,
        path: &str,
        query: &[(&str, &str)],
        what: &str,
    ) -> Result<Value, BlokError> {
        let said = self.ask(Method::GET, path, query, None).await?;
        self.web.done(said, what)
    }

    /// The same, `None` where the token may not look or there is nothing.
    async fn maybe(&self, path: &str) -> Result<Option<Value>, BlokError> {
        let query = [("per_page", "100")];
        let said = self.ask(Method::GET, path, &query, None).await?;
        Ok(said.status.is_success().then_some(said.body))
    }

    async fn write(&self, method: Method, path: &str, body: &Value) -> Result<Said, BlokError> {
        self.ask(method, path, &[], Some(body)).await
    }

    async fn branch(&self, branch: &str) -> Result<Option<Tip>, BlokError> {
        let path = format!("branches/{branch}");
        let said = self.ask(Method::GET, &path, &[], None).await?;
        if said.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let body = self.web.done(said, "read a branch")?;
        Ok(Some(Tip {
            commit: self.sha(&body["commit"])?,
            tree: self.sha(&body["commit"]["commit"]["tree"])?,
            protected: body["protected"] == true,
        }))
    }

    fn sha(&self, body: &Value) -> Result<String, BlokError> {
        let sha = body["sha"].as_str().map(str::to_owned);
        sha.ok_or_else(|| self.web.strange("a commit"))
    }

    /// The pull requests from Studio's branch, the newest first.
    async fn pulls(&self, state: &str) -> Result<Vec<Value>, BlokError> {
        let owner = self.at.repository.split('/').next().unwrap_or_default();
        let head = format!("{owner}:{}", self.at.branch);
        let query = [
            ("head", head.as_str()),
            ("base", self.at.base.as_str()),
            ("state", state),
            ("sort", "updated"),
            ("direction", "desc"),
            ("per_page", "10"),
        ];
        match self.get("pulls", &query, "list the pull requests").await? {
            Value::Array(list) => Ok(list),
            _ => Err(self.web.strange("a list")),
        }
    }

    async fn tree(&self, files: &Files<'_>) -> Result<String, BlokError> {
        let (over, changed) = match files {
            Files::Of(tip) => return Ok(tip.tree.clone()),
            Files::Over(tip, changed) => (&tip.tree, changed),
        };
        let entry = |(path, text): (&String, &Option<String>)| {
            let mut entry = json!({ "path": path, "mode": "100644", "type": "blob" });
            match text {
                Some(text) => entry["content"] = json!(text),
                None => entry["sha"] = Value::Null,
            }
            entry
        };
        let entries: Vec<Value> = changed.iter().map(entry).collect();
        let body = json!({ "base_tree": over, "tree": entries });
        let said = self.write(Method::POST, "git/trees", &body).await?;
        self.sha(&self.web.done(said, "write the files")?)
    }
}

/// What a pull request says of itself.
fn pull_of(pull: &Value) -> Option<Pull> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    Some(Pull {
        number: pull["number"].as_u64()?,
        url: text(&pull["html_url"]),
        title: text(&pull["title"]),
        head: text(&pull["head"]["sha"]),
    })
}

/// GitHub sends the lines of a file too, which are not kept.
fn file_of(file: &Value) -> FileGap {
    FileGap {
        path: file["filename"].as_str().unwrap_or_default().to_owned(),
        from: file["previous_filename"].as_str().map(str::to_owned),
        action: match file["status"].as_str() {
            Some("added" | "copied") => "create",
            Some("removed") => "delete",
            Some("renamed") => "move",
            _ => "edit",
        },
        added: file["additions"].as_u64(),
        removed: file["deletions"].as_u64(),
    }
}

fn made_of(commit: &Value) -> Made {
    let (sha, commit) = (&commit["sha"], &commit["commit"]);
    let author = &commit["author"];
    let at = author["date"].as_str();
    let at = at.and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok());
    Made::new(
        sha.as_str().unwrap_or_default().to_owned(),
        commit["message"].as_str().unwrap_or_default(),
        author["name"].as_str().unwrap_or_default(),
        at.map(|at| at.timestamp_millis()),
    )
}

fn checks(tests: &mut Tests, said: Option<&Value>) {
    let Some(said) = said else {
        tests.hidden = true;
        return;
    };
    for run in said["check_runs"].as_array().into_iter().flatten() {
        let state = match run["conclusion"].as_str() {
            None => "running",
            Some("success" | "neutral" | "skipped") => "passed",
            Some(_) => "failed",
        };
        tests.add(&run["name"], state, &run["html_url"]);
    }
}

fn statuses(tests: &mut Tests, said: Option<&Value>) {
    let Some(said) = said else {
        tests.hidden = true;
        return;
    };
    for status in said["statuses"].as_array().into_iter().flatten() {
        let state = match status["state"].as_str() {
            Some("success") => "passed",
            Some("pending") => "running",
            _ => "failed",
        };
        tests.add(&status["context"], state, &status["target_url"]);
    }
}

#[async_trait]
impl Host for GitHub {
    async fn tips(&self) -> Result<(Option<Tip>, Option<Tip>), BlokError> {
        let base = self.branch(&self.at.base).await?;
        if base.is_none() {
            return Ok((None, None));
        }
        Ok((base, self.branch(&self.at.branch).await?))
    }

    async fn gap(&self, base: &Tip, studio: &Tip) -> Result<Option<Gap>, BlokError> {
        let path = format!("compare/{}...{}", base.commit, studio.commit);
        let found = self.get(&path, &[], "compare two branches").await?;
        if found["ahead_by"].as_u64().unwrap_or_default() == 0 {
            return Ok(None);
        }
        let list = |name: &str| found[name].as_array().into_iter().flatten();
        let closed = self.pulls("closed").await?;
        let merged = closed.iter().any(|pull| {
            pull["head"]["sha"] == studio.commit.as_str() && !pull["merged_at"].is_null()
        });
        Ok(Some(Gap {
            behind: found["behind_by"].as_u64().unwrap_or_default() > 0,
            from: self.sha(&found["merge_base_commit"])?,
            files: list("files").map(file_of).collect(),
            commits: list("commits").map(made_of).collect(),
            merged,
        }))
    }

    async fn zip(&self, commit: &str) -> Result<std::fs::File, BlokError> {
        let url = self.url(&format!("zipball/{commit}"), &[])?;
        let mut answer = self.send(Method::GET, url, None).await?;
        if !answer.status().is_success() {
            return Err(self.web.no(answer, "send the files").await);
        }
        let io = |e: std::io::Error| crate::project::cli_io("keep the repository's files", &e);
        let mut file = tempfile::tempfile().map_err(io)?;
        let mut size = 0;
        while let Some(chunk) = answer.chunk().await.map_err(|e| self.web.away(&e))? {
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

    async fn text(&self, path: &str, commit: &str) -> Result<Option<String>, BlokError> {
        let query = [("ref", commit)];
        let path = format!("contents/{path}");
        let said = self.ask(Method::GET, &path, &query, None).await?;
        if said.status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let body = self.web.done(said, "read a file")?;
        let packed: String = body["content"]
            .as_str()
            .unwrap_or_default()
            .split_whitespace()
            .collect();
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, packed);
        let text = bytes.ok().and_then(|bytes| String::from_utf8(bytes).ok());
        text.map(Some).ok_or_else(|| self.web.strange("a file"))
    }

    async fn commit(&self, new: &NewCommit<'_>) -> Result<Option<String>, BlokError> {
        let tree = self.tree(&new.files).await?;
        // The address is nobody's: a name is all a key has.
        let author = json!({ "name": new.who, "email": "studio@blok.invalid" });
        let body = json!({
            "message": new.message, "tree": tree, "parents": new.parents, "author": author,
        });
        let said = self.write(Method::POST, "git/commits", &body).await?;
        let commit = self.sha(&self.web.done(said, "make a commit")?)?;
        let branch = &self.at.branch;
        let said = if new.end.is_some() {
            let body = json!({ "sha": commit, "force": false });
            let path = format!("git/refs/heads/{branch}");
            self.write(Method::PATCH, &path, &body).await?
        } else {
            let body = json!({ "sha": commit, "ref": format!("refs/heads/{branch}") });
            self.write(Method::POST, "git/refs", &body).await?
        };
        if said.status.is_success() {
            return Ok(Some(commit));
        }
        let now = self.branch(branch).await?.map(|tip| tip.commit);
        if now.as_deref() != new.end {
            return Ok(None);
        }
        if said.is_protected() {
            return Err(branch_protected(&self.at));
        }
        self.web.done(said, "move the branch")?;
        Err(self.web.strange("a branch"))
    }

    async fn catch_up(&self, base: &str, _studio: &str, message: &str) -> Result<bool, BlokError> {
        let body = json!({ "base": self.at.branch, "head": base, "commit_message": message });
        let said = self.write(Method::POST, "merges", &body).await?;
        Ok(said.status == StatusCode::CREATED)
    }

    async fn join(
        &self,
        _base: &str,
        head: &str,
        (_, message): (&str, &str),
    ) -> Result<Joined, BlokError> {
        let body = json!({ "base": self.at.base, "head": head, "commit_message": message });
        let said = self.write(Method::POST, "merges", &body).await?;
        if said.is_protected() {
            return Ok(Joined::Protected);
        }
        match said.status {
            StatusCode::CONFLICT => Ok(Joined::Conflict),
            StatusCode::NO_CONTENT => Ok(Joined::Done(None, None)),
            _ => {
                let made = self.web.done(said, "join the branches")?;
                let page = made["html_url"].as_str().map(str::to_owned);
                Ok(Joined::Done(Some(self.sha(&made)?), page))
            }
        }
    }

    async fn open_pulls(&self) -> Result<Vec<Pull>, BlokError> {
        Ok(self
            .pulls("open")
            .await?
            .iter()
            .filter_map(pull_of)
            .collect())
    }

    async fn joins(&self, pull: &Pull) -> Result<Option<bool>, BlokError> {
        let path = format!("pulls/{}", pull.number);
        let whole = self.get(&path, &[], "read a pull request").await?;
        Ok(whole["mergeable"].as_bool())
    }

    async fn open_pull(&self, title: &str, body: &str) -> Result<Pull, BlokError> {
        let body = json!({
            "title": title, "head": self.at.branch, "base": self.at.base, "body": body,
        });
        let said = self.write(Method::POST, "pulls", &body).await?;
        let pull = self.web.done(said, "open the pull request")?;
        pull_of(&pull).ok_or_else(|| self.web.strange("a pull request"))
    }

    async fn close_pull(&self, pull: &Pull) -> Result<(), BlokError> {
        let path = format!("pulls/{}", pull.number);
        let closed = json!({ "state": "closed" });
        let said = self.write(Method::PATCH, &path, &closed).await?;
        self.web.done(said, "close the pull request")?;
        Ok(())
    }

    async fn tests(&self, commit: &str) -> Result<Tests, BlokError> {
        let mut tests = Tests::default();
        let path = format!("commits/{commit}/check-runs");
        checks(&mut tests, self.maybe(&path).await?.as_ref());
        let path = format!("commits/{commit}/status");
        statuses(&mut tests, self.maybe(&path).await?.as_ref());
        Ok(tests)
    }
}
