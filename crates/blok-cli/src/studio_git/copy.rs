//! The project as a commit of its repository has it, in a folder of this process, for
//! [`Files`] to work on as it does under `blokctl dev`.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path};

use blok_domain::{BlokError, ErrorCategory};

use super::refuse;
use crate::commands::studio_files::{DRAFTS, Files, LAYOUT};
use crate::project::cli_io;

/// A file larger than this is no workflow or handler.
const FILE_MOST: u64 = 2 * 1024 * 1024;
const ALL_MOST: u64 = 64 * 1024 * 1024;

/// What a commit of Studio may hold. A connection, a variable or a draft has no way in.
pub(super) fn is_ours(file: &str) -> bool {
    file == "blok.json"
        || file.starts_with("workflows/")
        || is_query(file)
        || file
            .strip_prefix(LAYOUT)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn is_query(file: &str) -> bool {
    let name = file.strip_prefix("queries/");
    name.and_then(|name| name.strip_suffix(".sql")).is_some()
}

/// What is read beside them: code that names a workflow stops its move.
fn is_read(file: &str) -> bool {
    is_ours(file) || file.starts_with("nodes/")
}

pub(super) struct Copy {
    pub files: Files,
    dir: tempfile::TempDir,
    /// Each file a commit may hold, as the commit this is of has it.
    committed: BTreeMap<String, String>,
}

impl Copy {
    /// `folder` is the project's in the repository, or nothing.
    pub(super) fn unpack(zip: std::fs::File, folder: &str) -> Result<Self, BlokError> {
        let dir = tempfile::Builder::new().prefix("blok-studio-").tempdir();
        let dir = dir.map_err(|e| cli_io("make a folder for the repository", &e))?;
        let broken = |e: zip::result::ZipError| {
            let why = format!("The files GitHub sent do not open: {e}.");
            refuse("git_away", ErrorCategory::Dependency, why)
        };
        let mut zip = zip::ZipArchive::new(zip).map_err(broken)?;
        let mut left = ALL_MOST;
        for index in 0..zip.len() {
            let entry = zip.by_index(index).map_err(broken)?;
            let name = entry.name().map_err(broken)?;
            let Some(file) = project_file(&name, folder).filter(|file| is_read(file)) else {
                continue;
            };
            if !entry.is_file() || entry.is_symlink() || entry.size() > FILE_MOST {
                continue;
            }
            // The size an archive says is not to be believed.
            let mut bytes = Vec::new();
            let mut some = entry.take(FILE_MOST);
            let io = |e: std::io::Error| cli_io(&format!("unpack {file}"), &e);
            some.read_to_end(&mut bytes).map_err(io)?;
            left = left.saturating_sub(bytes.len() as u64);
            if left == 0 {
                let why = "The project's workflows and nodes are over 64 MB.".to_owned();
                return Err(refuse("git_too_large", ErrorCategory::Validation, why));
            }
            let Ok(text) = String::from_utf8(bytes) else {
                continue;
            };
            write(dir.path(), &file, &text)?;
        }
        let mut copy = Self {
            files: Files::over(dir.path())?,
            dir,
            committed: BTreeMap::new(),
        };
        if !copy.dir.path().join("blok.json").is_file() {
            let why = "There is no blok.json there. Say the project's folder in blok.json \"studio\": { \"git\": { \"folder\" } }.";
            return Err(refuse(
                "git_no_project",
                ErrorCategory::Configuration,
                why.into(),
            ));
        }
        copy.committed = copy.now()?;
        Ok(copy)
    }

    pub(super) fn path(&self) -> &Path {
        self.dir.path()
    }

    /// The files a commit may hold, as they are now.
    fn now(&self) -> Result<BTreeMap<String, String>, BlokError> {
        let mut all = self.texts("workflows")?;
        all.extend(self.texts(LAYOUT)?);
        all.extend(self.texts("queries")?);
        if let Ok(text) = std::fs::read_to_string(self.dir.path().join("blok.json")) {
            all.insert("blok.json".to_owned(), text);
        }
        Ok(all)
    }

    /// The text files in `folder`, by their path in the project.
    pub(super) fn texts(&self, folder: &str) -> Result<BTreeMap<String, String>, BlokError> {
        let mut found = Vec::new();
        crate::project::collect_files_with_suffix(&self.path().join(folder), "", &mut found)?;
        let read = |path: &std::path::PathBuf| {
            let file = path.strip_prefix(self.path()).ok()?.to_str()?.to_owned();
            Some((file, std::fs::read_to_string(path).ok()?))
        };
        Ok(found.iter().filter_map(read).collect())
    }

    pub(super) fn drafts(&self) -> Result<BTreeMap<String, String>, BlokError> {
        let all = self.texts(DRAFTS)?.into_iter();
        let name = |file: String| {
            file.strip_prefix(DRAFTS)?
                .strip_prefix('/')
                .map(str::to_owned)
        };
        Ok(all
            .filter_map(|(file, text)| Some((name(file)?, text)))
            .collect())
    }

    /// Each file that is not as the commit has it: its text, or nothing when it is gone.
    pub(super) fn changed(&self) -> Result<BTreeMap<String, Option<String>>, BlokError> {
        let now = self.now()?;
        let gone = self
            .committed
            .keys()
            .filter(|file| !now.contains_key(*file));
        let mut changed: BTreeMap<String, Option<String>> =
            gone.map(|file| (file.clone(), None)).collect();
        for (file, text) in now {
            if self.committed.get(&file) != Some(&text) {
                changed.insert(file, Some(text));
            }
        }
        Ok(changed)
    }

    /// The commit that holds `changed` was made.
    pub(super) fn is_committed(&mut self, changed: BTreeMap<String, Option<String>>) {
        for (file, text) in changed {
            match text {
                Some(text) => self.committed.insert(file, text),
                None => self.committed.remove(&file),
            };
        }
    }

    pub(super) fn committed(&self, file: &str) -> Option<&String> {
        self.committed.get(file)
    }

    /// `text` in the file, or no file.
    pub(super) fn set(&self, file: &str, text: Option<&str>) -> Result<(), BlokError> {
        if let Some(text) = text {
            return write(self.path(), file, text);
        }
        let path = crate::inside::guard(self.path(), file)?;
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(cli_io("drop a file", &e)),
            _ => Ok(()),
        }
    }
}

fn write(root: &Path, file: &str, text: &str) -> Result<(), BlokError> {
    crate::inside::write(root, file, text).map(drop)
}

/// The path in the project of an entry `owner-name-sha/<folder>/<path>`.
fn project_file(entry: &str, folder: &str) -> Option<String> {
    let (_, inside) = entry.split_once('/')?;
    let file = match folder {
        "" => inside,
        folder => inside.strip_prefix(folder)?.strip_prefix('/')?,
    };
    let plain = |part| matches!(part, Component::Normal(_));
    let plain = !file.contains('\\') && Path::new(file).components().all(plain);
    (plain && !file.is_empty()).then(|| file.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{is_ours, project_file};

    #[test]
    fn only_workflows_their_queries_and_drawing_and_the_project_file_go_in_a_commit() {
        for file in [
            "blok.json",
            "workflows/v1/a/a.json",
            "queries/orders/one.sql",
            "studio/layout/v1/a/a.json",
        ] {
            assert!(is_ours(file), "{file}");
        }
        for file in [
            ".blok/connections.secret.json",
            ".blok/studio/drafts/workflows/a.json",
            ".env",
            "nodes/v1/a/a.mjs",
            "studio/layouts.json",
            "workflows.json",
            "queries/orders/one.json",
            "migrations/0001_orders.sql",
        ] {
            assert!(!is_ours(file), "{file}");
        }
    }

    #[test]
    fn an_entry_outside_the_project_is_nobodys() {
        let of = |entry| project_file(entry, "services/api");
        assert_eq!(
            of("me-shop-1a/services/api/blok.json").as_deref(),
            Some("blok.json")
        );
        assert_eq!(of("me-shop-1a/services/apis/blok.json"), None);
        assert_eq!(of("me-shop-1a/services/api/../../etc/passwd"), None);
        assert_eq!(project_file("me-shop-1a//etc/passwd", ""), None);
        assert_eq!(project_file("me-shop-1a/", ""), None);
    }
}
