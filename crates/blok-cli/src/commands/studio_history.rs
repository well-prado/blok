//! The versions of a workflow as Git has them, for Studio under `blokctl dev` (BLOK-449): the
//! commits that changed its file, across the names it had.

use std::path::PathBuf;

use async_trait::async_trait;
use blok_domain::BlokError;
use blok_server::studio_api::history::{History, NOW, Version, Which};
use serde_json::{Value, json};

use crate::commands::releases::git;

/// A commit as `git log` prints it here; its file's name then is on a line of its own.
const FORMAT: &str = "--format=%x01%H%x00%ct%x00%an%x00%s";

pub(crate) struct GitHistory {
    project: PathBuf,
}

/// A version, and the file as that commit called it, from the top of the repository.
struct Commit {
    version: Version,
    path: String,
}

impl GitHistory {
    /// `None` when the project's folder is in no Git repository.
    pub(crate) fn open(project: PathBuf) -> Option<Self> {
        git(&project, &["rev-parse", "--git-dir"]).ok()?;
        Some(Self { project })
    }

    /// The commits of `file`, the newest first; the oldest is version 1, so a number stays its
    /// commit's when others come.
    fn commits(&self, file: &str) -> Vec<Commit> {
        let args = ["log", "--follow", "--name-status", FORMAT, "--", file];
        // A repository with no commit yet fails here: nothing is in its history.
        let said = git(&self.project, &args).unwrap_or_default();
        let entries: Vec<&str> = said.split('\u{1}').skip(1).collect();
        let total = entries.len();
        let read = |(index, entry): (usize, &&str)| {
            let (head, files) = entry.split_once('\n').unwrap_or((entry, ""));
            let mut head = head.split('\0');
            let mut next = || head.next().unwrap_or_default().to_owned();
            let (commit, at, by, message) = (next(), next(), next(), next());
            // `M  path`, or `R090  old  new`.
            let line = files.lines().find(|line| !line.is_empty())?;
            Some(Commit {
                version: Version {
                    version: (total - index).to_string(),
                    at_ms: at.parse::<i64>().unwrap_or_default() * 1_000,
                    by: Some(by),
                    message: Some(message),
                    commit: Some(commit),
                    removed: line.starts_with('D'),
                },
                path: line.rsplit('\t').next()?.to_owned(),
            })
        };
        entries.iter().enumerate().filter_map(read).collect()
    }

    /// The file's name and text in `version`.
    fn text(&self, file: &str, version: &str) -> Result<Option<(String, String)>, BlokError> {
        if version == NOW {
            let path = crate::inside::guard(&self.project, file)?;
            let text = std::fs::read_to_string(path).ok();
            return Ok(text.map(|text| (file.to_owned(), text)));
        }
        let commits = self.commits(file);
        let found = commits.iter().find(|one| one.version.version == version);
        let Some(found) = found.filter(|one| !one.version.removed) else {
            return Ok(None);
        };
        let commit = found.version.commit.as_deref().unwrap_or_default();
        let text = git(
            &self.project,
            &["show", &format!("{commit}:{}", found.path)],
        )?;
        Ok(Some((found.path.clone(), text)))
    }
}

/// Only a workflow's file: the rest of the folder is not Studio's to show.
fn file_of(of: Which<'_>) -> Option<String> {
    let file = of.file?;
    let inside = file.starts_with("workflows/") && !file.split('/').any(|part| part == "..");
    inside.then(|| file.to_owned())
}

/// Runs `work` away from the requests: it waits for `git`.
async fn away<T: Send + 'static>(
    history: &GitHistory,
    work: impl FnOnce(&GitHistory) -> Result<T, BlokError> + Send + 'static,
) -> Result<T, BlokError> {
    let history = GitHistory {
        project: history.project.clone(),
    };
    let done = tokio::task::spawn_blocking(move || work(&history)).await;
    done.map_err(|e| BlokError::unexpected(e.to_string(), "studio.history"))?
}

#[async_trait]
impl History for GitHistory {
    fn source(&self) -> &'static str {
        "git"
    }

    async fn versions(&self, of: Which<'_>, limit: usize) -> Result<Vec<Version>, BlokError> {
        let Some(file) = file_of(of) else {
            return Ok(Vec::new());
        };
        let commits = away(self, move |history| Ok(history.commits(&file))).await?;
        let versions = commits.into_iter().map(|commit| commit.version);
        Ok(versions.take(limit).collect())
    }

    async fn read(&self, of: Which<'_>, version: &str) -> Result<Option<Value>, BlokError> {
        let Some(file) = file_of(of) else {
            return Ok(None);
        };
        let version = version.to_owned();
        let found = away(self, move |history| history.text(&file, &version)).await?;
        Ok(found.map(|(file, text)| {
            let extension = file.rsplit('.').next().unwrap_or_default();
            let language = match extension {
                "rs" => "rust",
                "ts" => "typescript",
                _ => "json",
            };
            let definition = serde_json::from_str::<Value>(&text).ok();
            json!({ "file": file, "language": language, "text": text, "definition": definition })
        }))
    }
}
