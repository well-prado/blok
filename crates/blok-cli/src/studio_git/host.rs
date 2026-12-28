//! What Studio asks of the server a repository is at, whichever that is (CLOUD-627).

use std::collections::BTreeMap;

use async_trait::async_trait;
use blok_domain::BlokError;
use serde_json::{Value, json};

/// A branch's last commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Tip {
    pub commit: String,
    /// Its folder, where the server says it with the branch.
    pub tree: String,
    /// Changes get there only by a pull request, or the token may not know.
    pub protected: bool,
}

/// What Studio's branch has that the other does not.
#[derive(Debug, Clone)]
pub(super) struct Gap {
    pub behind: bool,
    /// The commit both come from.
    pub from: String,
    pub files: Vec<FileGap>,
    pub commits: Vec<Made>,
    /// Its pull request was joined, as one commit or several.
    pub merged: bool,
}

/// A file that waits to be published.
#[derive(Debug, Clone)]
pub(super) struct FileGap {
    /// From the top of the repository.
    pub path: String,
    /// Where it was.
    pub from: Option<String>,
    /// `create`, `edit`, `move` or `delete`.
    pub action: &'static str,
    pub added: Option<u64>,
    pub removed: Option<u64>,
}

/// A commit that waits to be published.
#[derive(Debug, Clone)]
pub(super) struct Made {
    pub commit: String,
    pub title: String,
    pub by: String,
    pub at_ms: Option<i64>,
}

impl Made {
    pub(super) fn new(commit: String, message: &str, by: &str, at_ms: Option<i64>) -> Self {
        let title = message.lines().next().unwrap_or_default();
        Self {
            commit,
            title: title.chars().take(200).collect(),
            by: by.to_owned(),
            at_ms,
        }
    }
}

/// What a new commit on Studio's branch holds.
pub(super) enum Files<'a> {
    /// The files of a commit, with these changed: from the top of the repository, a text each, or
    /// nothing for one that goes.
    Over(&'a Tip, BTreeMap<String, Option<String>>),
    /// The files of a commit.
    Of(&'a Tip),
}

/// A commit to be made at the end of Studio's branch.
pub(super) struct NewCommit<'a> {
    pub files: Files<'a>,
    pub parents: Vec<&'a str>,
    pub message: &'a str,
    pub who: &'a str,
    /// Where the branch is, or nothing when there is none.
    pub end: Option<&'a str>,
}

/// A pull request, or a merge request.
#[derive(Debug, Clone)]
pub(super) struct Pull {
    pub number: u64,
    pub url: String,
    pub title: String,
    /// The commit it was at, whole or its first characters.
    pub head: String,
}

impl Pull {
    pub(super) fn shown(&self) -> Value {
        json!({ "number": self.number, "url": self.url, "title": self.title })
    }

    pub(super) fn is_at(&self, commit: &str) -> bool {
        self.head.len() >= 7 && commit.starts_with(&self.head)
    }
}

/// How joining two branches went.
pub(super) enum Joined {
    /// The commit, or nothing when they were joined already, and its page.
    Done(Option<String>, Option<String>),
    Conflict,
    /// A rule of the repository does not let it.
    Protected,
}

/// What the repository's own tests say of a commit.
#[derive(Debug, Default)]
pub(super) struct Tests {
    pub list: Vec<Value>,
    /// The token may not see all of them.
    pub hidden: bool,
}

impl Tests {
    /// `state` is `passed`, `failed` or `running`.
    pub(super) fn add(&mut self, name: &Value, state: &str, url: &Value) {
        self.list
            .push(json!({ "name": name, "state": state, "url": url }));
    }

    pub(super) fn state(&self) -> &'static str {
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

#[async_trait]
pub(super) trait Host: Send + Sync {
    /// The last commit of the branch that is deployed, and of Studio's.
    async fn tips(&self) -> Result<(Option<Tip>, Option<Tip>), BlokError>;

    /// `None` when `studio` has nothing of its own.
    async fn gap(&self, base: &Tip, studio: &Tip) -> Result<Option<Gap>, BlokError>;

    /// The project at `commit`, zipped, with one folder at its top, in a file with no name. Whoever
    /// asks has room on the disk for it.
    async fn zip(&self, commit: &str) -> Result<std::fs::File, BlokError>;

    /// The text of the file `path`, from the top of the repository, at `commit`.
    async fn text(&self, path: &str, commit: &str) -> Result<Option<String>, BlokError>;

    /// Commits to Studio's branch: the commit, or `None` when somebody else's came first.
    async fn commit(&self, new: &NewCommit<'_>) -> Result<Option<String>, BlokError>;

    /// Takes the commit `base` into Studio's branch, which is at `studio`; false when the two do
    /// not join by themselves.
    async fn catch_up(&self, base: &str, studio: &str, message: &str) -> Result<bool, BlokError>;

    /// Joins the commit `head` into the branch that is deployed, which is at `base`.
    async fn join(
        &self,
        base: &str,
        head: &str,
        (who, message): (&str, &str),
    ) -> Result<Joined, BlokError>;

    /// The open pull requests from Studio's branch, the newest first.
    async fn open_pulls(&self) -> Result<Vec<Pull>, BlokError>;

    /// Whether the server can join it by itself; `None` when it does not know, or not yet.
    async fn joins(&self, pull: &Pull) -> Result<Option<bool>, BlokError>;

    async fn open_pull(&self, title: &str, body: &str) -> Result<Pull, BlokError>;

    async fn close_pull(&self, pull: &Pull) -> Result<(), BlokError>;

    async fn tests(&self, commit: &str) -> Result<Tests, BlokError>;
}
