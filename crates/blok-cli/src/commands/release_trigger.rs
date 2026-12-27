//! Starts the workflows with a `release` trigger once for each published version (ADR 0082), under
//! `serve --workers`, in the background: `/ready` waits for none of it.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory, Workflow};
use blok_engine::{Engine, StudioMetadataStore, freeze};
use sha2::{Digest, Sha256};

/// What an app is made of. Not here: what a build or a run writes, and texts nothing runs.
const PARTS: [&str; 10] = [
    "blok.json",
    "blok.lock",
    "client",
    "locks",
    "migrations",
    "nodes",
    "queries",
    "schemas",
    "templates",
    "workflows",
];
const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(60);

/// Stops when dropped.
pub(crate) struct ReleaseTask(tokio::task::JoinHandle<()>);

impl Drop for ReleaseTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// None when no workflow asks for it. A store that does not answer is asked again, without end.
pub(crate) fn spawn(
    project_dir: &Path,
    engine: &Arc<Engine>,
    marks: &Arc<dyn StudioMetadataStore>,
    workflows: &[(String, Workflow)],
) -> Result<Option<ReleaseTask>, BlokError> {
    let on_release = |(_, wf): &(String, Workflow)| {
        let trigger = wf.trigger.as_ref();
        trigger.is_some_and(|trigger| trigger.release.is_some())
    };
    if !workflows.iter().any(on_release) {
        return Ok(None);
    }
    let version = version(project_dir).map_err(|e| {
        BlokError::new(
            "release_unknown",
            format!("The project's files, which name its version, could not be read: {e}"),
            "cli.serve",
            ErrorCategory::Configuration,
        )
    })?;
    let (engine, marks) = (Arc::clone(engine), Arc::clone(marks));
    Ok(Some(ReleaseTask(tokio::spawn(async move {
        let mut wait = FIRST_RETRY;
        loop {
            let work = freeze().background().await;
            let started = engine.start_releases(marks.as_ref(), &version).await;
            drop(work);
            match started {
                Ok(0) => return,
                Ok(n) => {
                    eprintln!("blok: version {version} is new, so {n} release workflow(s) start");
                    return;
                }
                Err(err) => eprintln!("[blok-worker] release {version} error: {}", err.message),
            }
            tokio::time::sleep(wait).await;
            wait = (wait * 2).min(LAST_RETRY);
        }
    }))))
}

/// The first 16 hex digits of the SHA-256 of the project's files: the same files are the same
/// version, whoever builds or publishes them.
fn version(project_dir: &Path) -> std::io::Result<String> {
    let mut hash = Sha256::new();
    for part in PARTS {
        add(&mut hash, project_dir, Path::new(part))?;
    }
    let digest = hash.finalize();
    let mut name = String::with_capacity(16);
    for byte in &digest[..8] {
        let _ = write!(name, "{byte:02x}");
    }
    Ok(name)
}

fn add(hash: &mut Sha256, root: &Path, path: &Path) -> std::io::Result<()> {
    let full = root.join(path);
    let Ok(meta) = std::fs::metadata(&full) else {
        return Ok(()); // An app need not have every part, and a link may lead nowhere.
    };
    if !meta.is_dir() {
        let bytes = std::fs::read(&full)?;
        let name = path.to_string_lossy();
        for text in [name.as_bytes(), &bytes] {
            hash.update((text.len() as u64).to_le_bytes());
            hash.update(text);
        }
        return Ok(());
    }
    let mut names = std::fs::read_dir(&full)?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<Result<Vec<_>, _>>()?;
    names.sort();
    for name in names {
        let text = name.to_string_lossy();
        if !text.starts_with('.') && text != "node_modules" {
            add(hash, root, &path.join(&name))?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::version;

    #[test]
    fn the_files_name_the_version() {
        let dir = std::env::temp_dir().join(format!("blok-version-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let write = |path: &str, text: &str| {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("blok.json", "{}");
        write("workflows/a.json", "1");
        let first = version(&dir).unwrap();
        assert_eq!(first.len(), 16);
        for outside in [
            "README.md",
            ".blok/dev.sqlite",
            "nodes/a/node_modules/b/index.js",
            "nodes/.DS_Store",
        ] {
            write(outside, "x");
            assert_eq!(version(&dir).unwrap(), first, "{outside}");
        }
        write("workflows/a.json", "2");
        assert_ne!(version(&dir).unwrap(), first);
        write("workflows/a.json", "1");
        assert_eq!(
            version(&dir).unwrap(),
            first,
            "a rollback is the old version"
        );
        // A file that takes another's name is another app.
        std::fs::rename(dir.join("workflows/a.json"), dir.join("workflows/b.json")).unwrap();
        assert_ne!(version(&dir).unwrap(), first);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
