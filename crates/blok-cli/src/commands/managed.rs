//! Files `blokctl` generates that the app may then edit (`AGENTS.md`, `CLAUDE.md`, the
//! `deploy init` files). Each is kept as generated in `.blok/managed-base/<path>`, so
//! `blokctl upgrade` brings in a new release's version with a 3-way merge, the way
//! `blokctl upgrade block` does, and never drops the app's edits.

use std::path::Path;

use blok_domain::BlokError;
use blok_registry::merge_three_way;

use crate::project::cli_io;

/// Where the generated copy of each managed file is kept (committed with the app).
pub(crate) const BASE_DIR: &str = ".blok/managed-base";
/// Where `blokctl upgrade` leaves a new version it could not merge (no generated copy kept).
pub(crate) const PROPOSAL_DIR: &str = ".blok/upgrade";

/// What `refresh` did (or, without `apply`, would do) to one managed file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refresh {
    /// The app does not have the file: left alone.
    Missing,
    /// Already the new version.
    Current,
    /// Unedited, replaced by the new version.
    Updated,
    /// Edited, the new version merged in.
    Merged,
    /// Edited where the new version changed too: left with conflict markers.
    Conflict,
    /// Edited, and generated before `blokctl` kept a copy: the new version is written beside it
    /// under `.blok/upgrade/` to merge by hand.
    Proposed,
}

impl Refresh {
    pub(crate) const fn describe(self) -> &'static str {
        match self {
            Self::Missing => "not in this project",
            Self::Current => "up to date",
            Self::Updated => "updated",
            Self::Merged => "updated, your edits kept",
            Self::Conflict => "CONFLICT: resolve the <<<<<<< markers",
            Self::Proposed => {
                "edited by you: new version written to .blok/upgrade/ to merge by hand"
            }
        }
    }
}

/// Writes a file `blokctl` generated and keeps its generated copy.
pub(crate) fn write_managed(project_dir: &Path, rel: &str, content: &str) -> Result<(), BlokError> {
    write(&project_dir.join(rel), content)?;
    record(project_dir, rel, content)
}

/// Keeps `content` as the generated copy of `rel`.
pub(crate) fn record(project_dir: &Path, rel: &str, content: &str) -> Result<(), BlokError> {
    write(&project_dir.join(BASE_DIR).join(rel), content)
}

/// Brings `rel` to `new`, keeping the app's edits; writes only when `apply`.
pub(crate) fn refresh(
    project_dir: &Path,
    rel: &str,
    new: &str,
    apply: bool,
) -> Result<Refresh, BlokError> {
    let dest = project_dir.join(rel);
    let Ok(ours) = std::fs::read_to_string(&dest) else {
        return Ok(Refresh::Missing);
    };
    let base = std::fs::read_to_string(project_dir.join(BASE_DIR).join(rel)).ok();
    let (outcome, content) = if ours == new {
        (Refresh::Current, None)
    } else if base.as_deref() == Some(ours.as_str()) {
        (Refresh::Updated, Some(new.to_owned()))
    } else if let Some(base) = base {
        let merged = merge_three_way(&base, &ours, new);
        let outcome = if merged.had_conflicts {
            Refresh::Conflict
        } else {
            Refresh::Merged
        };
        (outcome, Some(merged.content))
    } else {
        if apply {
            write(&project_dir.join(PROPOSAL_DIR).join(rel), new)?;
        }
        return Ok(Refresh::Proposed);
    };
    if apply {
        if let Some(content) = content {
            write(&dest, &content)?;
        }
        record(project_dir, rel, new)?;
    }
    Ok(outcome)
}

fn write(path: &Path, content: &str) -> Result<(), BlokError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| cli_io("mkdir", &e))?;
    }
    std::fs::write(path, content).map_err(|e| cli_io("write managed file", &e))
}

/// A fresh empty folder for a test.
#[cfg(test)]
pub(crate) fn test_dir(tag: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("blok-{tag}-{}-{nanos}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(dir: &Path, rel: &str) -> String {
        std::fs::read_to_string(dir.join(rel)).unwrap_or_default()
    }

    #[test]
    fn an_unedited_file_takes_the_new_version() {
        let tmp = test_dir("managed-1");
        write_managed(&tmp, "Dockerfile", "FROM a:1\nRUN x\n").unwrap();
        let out = refresh(&tmp, "Dockerfile", "FROM a:2\nRUN x\n", true).unwrap();
        assert_eq!(out, Refresh::Updated);
        assert_eq!(read(&tmp, "Dockerfile"), "FROM a:2\nRUN x\n");
        let again = refresh(&tmp, "Dockerfile", "FROM a:2\nRUN x\n", true).unwrap();
        assert_eq!(again, Refresh::Current);
    }

    #[test]
    fn an_edited_file_keeps_its_edits() {
        let tmp = test_dir("managed-2");
        write_managed(&tmp, "AGENTS.md", "a\nb\nc\nd\n").unwrap();
        std::fs::write(tmp.join("AGENTS.md"), "a\nb\nc\nd\nmine\n").unwrap();
        let out = refresh(&tmp, "AGENTS.md", "A\nb\nc\nd\n", true).unwrap();
        assert_eq!(out, Refresh::Merged);
        assert_eq!(read(&tmp, "AGENTS.md"), "A\nb\nc\nd\nmine\n");
        assert_eq!(read(&tmp, ".blok/managed-base/AGENTS.md"), "A\nb\nc\nd\n");
    }

    #[test]
    fn a_check_writes_nothing() {
        let tmp = test_dir("managed-3");
        write_managed(&tmp, "CLAUDE.md", "old\n").unwrap();
        let out = refresh(&tmp, "CLAUDE.md", "new\n", false).unwrap();
        assert_eq!(out, Refresh::Updated);
        assert_eq!(read(&tmp, "CLAUDE.md"), "old\n");
    }

    #[test]
    fn a_file_without_a_generated_copy_gets_a_proposal() {
        let tmp = test_dir("managed-4");
        std::fs::write(tmp.join("Dockerfile"), "FROM custom\n").unwrap();
        let out = refresh(&tmp, "Dockerfile", "FROM new\n", true).unwrap();
        assert_eq!(out, Refresh::Proposed);
        assert_eq!(read(&tmp, "Dockerfile"), "FROM custom\n");
        assert_eq!(read(&tmp, ".blok/upgrade/Dockerfile"), "FROM new\n");
        assert_eq!(
            refresh(&tmp, "fly.toml", "x", true).unwrap(),
            Refresh::Missing
        );
    }
}
