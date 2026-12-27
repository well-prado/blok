//! From Studio's branch to the one that is deployed.

use std::time::{Duration, Instant};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use blok_server::studio_api::publish::{How, Publish, Publisher, Waiting};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use super::copy::Copy;
use super::github::Tip;
use super::{Gap, Git, Stand, github, plain_name, refuse};
use crate::project::{StudioPublish, is_workflow_test_file};

/// A page that shows this asks again and again, and each answer takes five questions to GitHub.
const SAID_FOR: Duration = Duration::from_secs(10);

fn conflict(code: &str, why: String) -> BlokError {
    refuse(code, ErrorCategory::Conflict, why)
}

fn at_ms(date: &Value) -> Option<i64> {
    let date = chrono::DateTime::parse_from_rfc3339(date.as_str()?).ok()?;
    Some(date.timestamp_millis())
}

/// What the repository's own tests say of a commit.
#[derive(Default)]
struct Tests {
    list: Vec<Value>,
    /// The token may not see all of them.
    hidden: bool,
}

impl Tests {
    fn add(&mut self, name: &Value, state: &str, url: &Value) {
        self.list
            .push(json!({ "name": name, "state": state, "url": url }));
    }

    fn checks(&mut self, said: Option<&Value>) {
        let Some(said) = said else {
            self.hidden = true;
            return;
        };
        for run in said["check_runs"].as_array().into_iter().flatten() {
            let state = match run["conclusion"].as_str() {
                None => "running",
                Some("success" | "neutral" | "skipped") => "passed",
                Some(_) => "failed",
            };
            self.add(&run["name"], state, &run["html_url"]);
        }
    }

    fn statuses(&mut self, said: Option<&Value>) {
        let Some(said) = said else {
            self.hidden = true;
            return;
        };
        for status in said["statuses"].as_array().into_iter().flatten() {
            let state = match status["state"].as_str() {
                Some("success") => "passed",
                Some("pending") => "running",
                _ => "failed",
            };
            self.add(&status["context"], state, &status["target_url"]);
        }
    }

    fn state(&self) -> &'static str {
        let any = |state: &str| self.list.iter().any(|test| test["state"] == state);
        match () {
            () if any("failed") => "failed",
            () if any("running") => "running",
            () if self.hidden => "unknown",
            () if self.list.is_empty() => "none",
            () => "passed",
        }
    }
}

impl Git {
    /// What waits, or the refusal of who looked at something else.
    fn seen<'a>(stand: &'a Stand, head: &str) -> Result<(&'a Tip, &'a Gap), BlokError> {
        let Some((tip, gap)) = stand.waiting() else {
            let why = "There is nothing to publish: what was saved here is on the branch already.";
            return Err(conflict("nothing_to_publish", why.to_owned()));
        };
        if tip.commit != head {
            let why =
                "Somebody saved something else since you looked. Look at it before you go on.";
            let err = conflict("head_changed", why.to_owned());
            return Err(err.with_details(json!({ "head": tip.commit })));
        }
        Ok((tip, gap))
    }

    /// How it may be published.
    fn ways(&self, base: &Tip) -> Vec<&'static str> {
        let only_asks = self.at.publish == Some(StudioPublish::PullRequest);
        let mut ways = vec!["pull_request"];
        if !only_asks && !base.protected {
            ways.push("merge");
        }
        ways
    }

    async fn tests(&self, commit: &str) -> Result<Value, BlokError> {
        let checks = format!("commits/{commit}/check-runs");
        let statuses = format!("commits/{commit}/status");
        let mut tests = Tests::default();
        tests.checks(self.github.maybe(&checks).await?.as_ref());
        tests.statuses(self.github.maybe(&statuses).await?.as_ref());
        Ok(json!({ "state": tests.state(), "list": tests.list }))
    }

    /// The open pull request, and whether GitHub can join it by itself; it may not know yet.
    async fn pull(&self) -> Result<(Value, Option<bool>), BlokError> {
        let Some(open) = self.pulls("open").await?.into_iter().next() else {
            return Ok((Value::Null, None));
        };
        let number = &open["number"];
        let path = format!("pulls/{number}");
        let whole = self.github.get(&path, &[], "read a pull request").await?;
        let pull = json!({ "number": number, "url": open["html_url"], "title": open["title"] });
        Ok((pull, whole["mergeable"].as_bool()))
    }

    async fn answer(&self, stand: &Stand) -> Result<Value, BlokError> {
        let at = &self.at;
        let mut answer = json!({
            "repository": at.repository, "branch": at.branch, "into": at.base,
            "protected": stand.base.protected, "ways": self.ways(&stand.base),
            "how": self.usual_word(), "head": null, "commits": [], "files": [], "pull": null,
            "tests": { "state": "none", "list": [] }, "conflict": null,
        });
        let Some((tip, gap)) = stand.waiting() else {
            return Ok(answer);
        };
        let (pull, joins) = self.pull().await?;
        let commits = gap.commits.iter().map(|commit| {
            let author = &commit["commit"]["author"];
            let message = commit["commit"]["message"].as_str().unwrap_or_default();
            json!({
                "commit": commit["sha"], "message": message.lines().next(),
                "by": author["name"], "atMs": at_ms(&author["date"]),
            })
        });
        answer["commits"] = commits.collect();
        answer["files"] = gap.files.iter().map(|file| self.shown(file)).collect();
        answer["head"] = json!(tip.commit);
        answer["pull"] = pull;
        answer["tests"] = self.tests(&tip.commit).await?;
        answer["conflict"] = match joins {
            Some(joins) => json!(!joins),
            None if !gap.behind => json!(false),
            None => Value::Null,
        };
        Ok(answer)
    }

    fn usual_word(&self) -> &'static str {
        match self.usual() {
            How::Merge => "merge",
            How::PullRequest => "pull_request",
        }
    }

    /// A changed file: by its path in the project, or in the repository when it is outside it.
    fn shown(&self, file: &Value) -> Value {
        let path = file["filename"].as_str().unwrap_or_default();
        let inside = |path: &str| self.at.in_project(path).unwrap_or(path).to_owned();
        let action = match file["status"].as_str() {
            Some("added" | "copied") => "create",
            Some("removed") => "delete",
            Some("renamed") => "move",
            _ => "edit",
        };
        json!({
            "file": inside(path), "action": action,
            "from": file["previous_filename"].as_str().map(inside),
            "added": file["additions"], "removed": file["deletions"],
            "outside": self.at.in_project(path).is_none(),
        })
    }

    /// The workflows among the changed files, as they would be deployed.
    fn workflows<'a>(
        &self,
        gap: &'a Gap,
        copy: &Copy,
    ) -> Result<Vec<(String, Option<String>)>, BlokError> {
        let of = |path: &'a Value| {
            let file = self.at.in_project(path.as_str()?)?;
            let path = std::path::Path::new(file);
            let json = path.extension().is_some_and(|end| end == "json");
            let workflow = file.starts_with("workflows/") && json && !is_workflow_test_file(path);
            workflow.then_some(file)
        };
        let names = |file: &'a Value| [of(&file["filename"]), of(&file["previous_filename"])];
        let files = gap.files.iter().flat_map(names).flatten();
        let whole = |file: &str| {
            copy.reads(file)?;
            Ok((file.to_owned(), copy.committed(file)?))
        };
        files.map(whole).collect()
    }

    /// The names of the queries among the changed files.
    fn queries(&self, gap: &Gap) -> Vec<String> {
        let name = |path: &Value| {
            let file = self.at.in_project(path.as_str()?)?;
            let name = file.strip_prefix("queries/")?.strip_suffix(".sql")?;
            Some(name.to_owned())
        };
        let names = |file: &Value| [name(&file["filename"]), name(&file["previous_filename"])];
        gap.files.iter().flat_map(names).flatten().collect()
    }

    async fn ask_to_join(
        &self,
        who: &str,
        ask: &Publish,
        stand: &Stand,
    ) -> Result<Value, BlokError> {
        let answer = |pull: &Value, made: bool| {
            json!({ "how": "pull_request", "made": made,
                "pull": { "number": pull["number"], "url": pull["html_url"], "title": pull["title"] } })
        };
        if let Some(open) = self.pulls("open").await?.first() {
            // It has what was saved since by itself.
            return Ok(answer(open, false));
        }
        let (title, more) = self.words(ask, stand);
        let who = plain_name(who);
        let body = json!({
            "title": title, "head": self.at.branch, "base": self.at.base,
            "body": format!("{more}Published in BLOK Studio by {who}."),
        });
        let said = self.github.write(Method::POST, "pulls", &body).await?;
        let pull = self.github.done(said, "open the pull request")?;
        Ok(answer(&pull, true))
    }

    /// The title, and what follows it.
    fn words(&self, ask: &Publish, stand: &Stand) -> (String, String) {
        let said = ask.message.as_deref().unwrap_or_default().trim();
        let (title, more) = said.split_once('\n').unwrap_or((said, ""));
        let more = match more.trim() {
            "" => String::new(),
            more => format!("{more}\n\n"),
        };
        if !title.is_empty() {
            return (title.trim().chars().take(200).collect(), more);
        }
        let files = stand.waiting().map_or(&[][..], |(_, gap)| &gap.files);
        let title = match files {
            [one] => format!(
                "Change {}",
                self.shown(one)["file"].as_str().unwrap_or("a file")
            ),
            many => format!("Change {} files in Studio", many.len()),
        };
        (title, more)
    }

    async fn join(&self, who: &str, ask: &Publish, stand: &Stand) -> Result<Value, BlokError> {
        let base = &self.at.base;
        let protected = || {
            let why = format!(
                "{base} is protected in {}: changes get there by a pull request.",
                self.at.repository
            );
            conflict("branch_protected", why)
        };
        // A token may be of somebody the rules let through. Studio does not use that.
        if stand.base.protected {
            return Err(protected());
        }
        if self.at.publish == Some(StudioPublish::PullRequest) {
            let why = "This project publishes by pull request (blok.json \"studio\": { \"git\": { \"publish\" } }).";
            return Err(conflict("only_pull_requests", why.to_owned()));
        }
        let (title, more) = self.words(ask, stand);
        let who = plain_name(who);
        let message = format!("{title}\n\n{more}Published in BLOK Studio by {who}.\n");
        let body = json!({ "base": base, "head": ask.head, "commit_message": message });
        let said = self.github.write(Method::POST, "merges", &body).await?;
        if said.is_protected() {
            return Err(protected());
        }
        match said.status {
            StatusCode::CONFLICT => {
                let why = format!(
                    "{base} changed in the same place. Open a pull request and settle it there, or discard what is here."
                );
                Err(conflict("publish_conflict", why))
            }
            StatusCode::NO_CONTENT => Ok(json!({ "how": "merge", "commit": null })),
            _ => {
                let made = self.github.done(said, "join the branches")?;
                Ok(
                    json!({ "how": "merge", "commit": github::sha(&made)?, "url": made["html_url"] }),
                )
            }
        }
    }
}

#[async_trait]
impl Publisher for Git {
    async fn waiting(&self) -> Result<Waiting, BlokError> {
        let mut state = self.state.lock().await;
        let stand = self.stand(&mut state, false).await?;
        let known = state.waiting.as_ref();
        let known = known.filter(|(at, _)| at.elapsed() < SAID_FOR);
        let answer = match known {
            Some((_, answer)) => answer.clone(),
            None => self.answer(&stand).await?,
        };
        state.waiting = Some((Instant::now(), answer.clone()));
        let Some((_, gap)) = stand.waiting() else {
            return Ok(Waiting {
                answer,
                workflows: Vec::new(),
                queries: Vec::new(),
            });
        };
        let (copy, _) = self.copy(&mut state, &stand).await?;
        Ok(Waiting {
            answer,
            workflows: self.workflows(gap, copy)?,
            queries: self.queries(gap),
        })
    }

    async fn file(&self, file: &str) -> Result<Value, BlokError> {
        let mut state = self.state.lock().await;
        let stand = self.stand(&mut state, false).await?;
        let shown = |entry: &&Value| self.shown(entry)["file"] == file;
        let found = stand.waiting().and_then(|(tip, gap)| {
            let entry = gap.files.iter().find(shown)?;
            Some((tip, gap, entry))
        });
        let Some((tip, gap, entry)) = found else {
            let why = format!("{file} is not among the files that wait to be published.");
            return Err(refuse("file_not_found", ErrorCategory::NotFound, why));
        };
        let path = entry["filename"].as_str().unwrap_or_default();
        let old = entry["previous_filename"].as_str().unwrap_or(path);
        let before = self.github.text(old, &gap.from).await?;
        let after = self.github.text(path, &tip.commit).await?;
        let diff = crate::draft::diff::unified(file, before.as_deref(), after.as_deref());
        Ok(json!({ "file": file, "before": before, "after": after, "diff": diff }))
    }

    fn usual(&self) -> How {
        match self.at.publish {
            Some(StudioPublish::Merge) => How::Merge,
            _ => How::PullRequest,
        }
    }

    async fn publish(&self, who: &str, ask: &Publish) -> Result<Value, BlokError> {
        let mut state = self.state.lock().await;
        let stand = self.stand(&mut state, true).await?;
        Self::seen(&stand, &ask.head)?;
        state.forget();
        match ask.how.unwrap_or_else(|| self.usual()) {
            How::PullRequest => self.ask_to_join(who, ask, &stand).await,
            How::Merge => self.join(who, ask, &stand).await,
        }
    }

    /// One more commit, with the files as they are deployed: what was saved stays in the history.
    async fn discard(&self, who: &str, head: &str) -> Result<Value, BlokError> {
        let mut state = self.state.lock().await;
        let stand = self.stand(&mut state, true).await?;
        let (tip, _) = Self::seen(&stand, head)?;
        state.forget();
        let parents = [tip.commit.as_str(), stand.base.commit.as_str()];
        let message = "Go back to what is deployed";
        let made = self
            .push(&stand, who, message, &stand.base.tree, &parents)
            .await?;
        let Some(commit) = made else {
            let why =
                "Somebody saved something else since you looked. Look at it before you go on.";
            return Err(conflict("head_changed", why.to_owned()));
        };
        for pull in self.pulls("open").await? {
            let path = format!("pulls/{}", pull["number"]);
            let closed = json!({ "state": "closed" });
            let said = self.github.write(Method::PATCH, &path, &closed).await?;
            self.github.done(said, "close the pull request")?;
        }
        Ok(json!({ "discarded": tip.commit, "commit": commit }))
    }
}
