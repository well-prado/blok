//! The versions a workflow had (BLOK-449). Where the project is, `blokctl dev` reads them from
//! Git; a published app has the releases `serve` wrote in its database.

use async_trait::async_trait;
use blok_domain::BlokError;
use blok_engine::releases::{PartKind, Releases};
use serde::Serialize;
use serde_json::{Value, json};

/// The version of what is there now, saved or published.
pub const NOW: &str = "now";

/// Which workflow, by both its names.
#[derive(Debug, Clone, Copy)]
pub struct Which<'a> {
    pub id: &'a str,
    /// Its file; none when the app does not have it any more.
    pub file: Option<&'a str>,
}

/// One version, for a list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub version: String,
    pub at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// The workflow was taken away in it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

#[async_trait]
pub trait History: Send + Sync {
    /// `git` or `releases`.
    fn source(&self) -> &'static str;
    /// The newest first.
    async fn versions(&self, of: Which<'_>, limit: usize) -> Result<Vec<Version>, BlokError>;
    /// `{ file, language, text, definition }` as version `version` (or [`NOW`]) had it. `text` or
    /// `definition` is null when that history does not have it.
    async fn read(&self, of: Which<'_>, version: &str) -> Result<Option<Value>, BlokError>;
}

#[async_trait]
impl History for Releases {
    fn source(&self) -> &'static str {
        "releases"
    }

    async fn versions(&self, of: Which<'_>, limit: usize) -> Result<Vec<Version>, BlokError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let changes = self.history(PartKind::Workflow, of.id, limit).await?;
        let version = |change: blok_engine::releases::Change| Version {
            version: change.number.to_string(),
            at_ms: change.at_ms,
            by: change.about.by,
            message: change.about.message,
            commit: change.about.commit,
            removed: change.change == "removed",
        };
        Ok(changes.into_iter().map(version).collect())
    }

    async fn read(&self, of: Which<'_>, version: &str) -> Result<Option<Value>, BlokError> {
        let number = if version == NOW {
            Some(i64::MAX)
        } else {
            version.parse().ok()
        };
        let Some(number) = number else {
            return Ok(None);
        };
        let kept = Self::read(self, PartKind::Workflow, of.id, number).await?;
        Ok(kept.map(|kept| {
            json!({ "file": kept["file"], "language": kept["language"], "text": kept["text"],
                "definition": kept["definition"], "lines": kept["lines"], "added": kept["added"] })
        }))
    }
}
