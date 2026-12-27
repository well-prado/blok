//! Drafts: copies of the project an agent works in (`.blok/drafts/<name>/`). `app/` is the copy it
//! changes and `base/` the files as they were, which tell what changed and whether the project
//! moved on since. Only `blokctl mcp apply`, typed by a person, brings a draft into the project.

mod diff;
pub(crate) mod policy;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::project::cli_io;

const FOLDER: &str = ".blok/drafts";
/// What a project of any size has less of, and a wrong folder (a home) has more of.
const MAX_FILES: usize = 20_000;

/// What is known of a draft besides its files.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Card {
    pub(crate) created_at: String,
    /// Set by `propose_change`, once `check` and the tests passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) proposed: Option<Proposed>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Proposed {
    pub(crate) title: String,
    pub(crate) description: String,
    /// The files that passed: a draft that changed since is not the one proposed.
    pub(crate) digest: String,
    /// What the person should know before they apply it.
    #[serde(default)]
    pub(crate) notes: Vec<String>,
}

/// One file a draft adds, changes or removes.
#[derive(Debug, Clone)]
pub(crate) struct Change {
    pub(crate) path: String,
    pub(crate) before: Option<Vec<u8>>,
    pub(crate) after: Option<Vec<u8>>,
}

impl Change {
    pub(crate) const fn what(&self) -> &'static str {
        match (&self.before, &self.after) {
            (None, _) => "added",
            (_, None) => "removed",
            _ => "changed",
        }
    }

    pub(crate) fn diff(&self) -> String {
        let text = |bytes: &Option<Vec<u8>>| {
            bytes
                .as_ref()
                .map(|b| String::from_utf8(b.clone()))
                .transpose()
        };
        match (text(&self.before), text(&self.after)) {
            (Ok(before), Ok(after)) => {
                diff::unified(&self.path, before.as_deref(), after.as_deref())
            }
            _ => format!("Binary file {} {}\n", self.path, self.what()),
        }
    }
}

pub(crate) struct Draft {
    project: PathBuf,
    pub(crate) name: String,
    dir: PathBuf,
}

pub(crate) fn refused(code: &str, message: impl Into<String>) -> BlokError {
    BlokError::new(code, message.into(), "cli.mcp", ErrorCategory::Validation)
}

impl Draft {
    fn at(project: &Path, folder: &str, name: &str) -> Result<Self, BlokError> {
        let fits = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if name.is_empty() || name.len() > 40 || !name.chars().all(fits) {
            return Err(refused(
                "invalid_draft_name",
                "A draft's name has lowercase letters, digits and \"-\", at most 40: add-slack-alert.",
            ));
        }
        let rel = format!("{folder}/{name}");
        Ok(Self {
            project: project.to_path_buf(),
            name: name.to_owned(),
            dir: crate::inside::guard(project, &rel)?,
        })
    }

    /// A new draft: the project's files as they are now, with no secret and no hidden file.
    pub(crate) fn start(project: &Path, name: &str) -> Result<Self, BlokError> {
        Self::start_in(project, FOLDER, name)
    }

    /// The same in `folder`, where whoever makes drafts of another kind keeps theirs.
    pub(crate) fn start_in(project: &Path, folder: &str, name: &str) -> Result<Self, BlokError> {
        let draft = Self::at(project, folder, name)?;
        if draft.dir.exists() {
            let message =
                format!("The draft \"{name}\" exists: go on with it, or take another name.");
            return Err(refused("draft_exists", message));
        }
        if !project.join("blok.json").is_file() {
            let message = format!(
                "{} has no blok.json: start the server in a BLOK project (`blokctl --cwd <folder> mcp`).",
                project.display()
            );
            return Err(refused("not_a_project", message));
        }
        let files = files(project, &ignored(project))?;
        // Whatever the project's own .gitignore says, a draft is nobody's commit.
        crate::inside::write(project, &format!("{folder}/.gitignore"), "*\n")?;
        for side in ["app", "base"] {
            for rel in &files {
                copy(&project.join(rel), &draft.dir.join(side).join(rel))?;
            }
        }
        draft.save(&Card {
            created_at: chrono::Utc::now().to_rfc3339(),
            proposed: None,
        })?;
        Ok(draft)
    }

    pub(crate) fn open(project: &Path, name: &str) -> Result<Self, BlokError> {
        let draft = Self::at(project, FOLDER, name)?;
        if draft.dir.join("draft.json").is_file() {
            return Ok(draft);
        }
        let names = list(project)?;
        let have = if names.is_empty() {
            "there is none yet".to_owned()
        } else {
            format!("there are {}", names.join(", "))
        };
        Err(refused(
            "no_such_draft",
            format!("There is no draft \"{name}\" ({have}). Make one with start_draft."),
        ))
    }

    /// The draft `name` of `folder`, when there is one.
    pub(crate) fn find_in(
        project: &Path,
        folder: &str,
        name: &str,
    ) -> Result<Option<Self>, BlokError> {
        let draft = Self::at(project, folder, name)?;
        Ok(draft.dir.join("draft.json").is_file().then_some(draft))
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    pub(crate) fn app(&self) -> PathBuf {
        self.dir.join("app")
    }

    pub(crate) fn card(&self) -> Result<Card, BlokError> {
        let raw = std::fs::read_to_string(self.dir.join("draft.json"))
            .map_err(|e| cli_io("read the draft", &e))?;
        serde_json::from_str(&raw).map_err(|e| refused("broken_draft", e.to_string()))
    }

    pub(crate) fn save(&self, card: &Card) -> Result<(), BlokError> {
        let text = serde_json::to_string_pretty(card)
            .map_err(|e| BlokError::unexpected(e.to_string(), "cli.mcp"))?;
        std::fs::create_dir_all(&self.dir).map_err(|e| cli_io("make the draft", &e))?;
        std::fs::write(self.dir.join("draft.json"), text).map_err(|e| cli_io("save the draft", &e))
    }

    /// The files somebody may read or write here.
    pub(crate) fn files(&self) -> Result<Vec<String>, BlokError> {
        let mut found = files(&self.app(), &BTreeSet::new())?;
        found.retain(|path| !policy::hidden(path));
        Ok(found)
    }

    /// Whether the project had `path` when the draft was made.
    pub(crate) fn known(&self, path: &str) -> bool {
        self.dir.join("base").join(path).is_file()
    }

    pub(crate) fn read(&self, path: &str) -> Result<String, BlokError> {
        let path = policy::clean(path).map_err(|why| refused("invalid_path", why))?;
        let missing = || refused("no_such_file", format!("The draft has no {path}."));
        if policy::hidden(&path) {
            return Err(missing());
        }
        let file = crate::inside::guard(&self.app(), &path)?;
        let size = file.metadata().ok().filter(std::fs::Metadata::is_file);
        if size.ok_or_else(missing)?.len() > policy::MAX_FILE as u64 {
            return Err(refused(
                "file_too_large",
                format!("{path} is over 512 KiB."),
            ));
        }
        let bytes = std::fs::read(&file).map_err(|e| cli_io("read the file", &e))?;
        String::from_utf8(bytes)
            .map_err(|_| refused("not_text", format!("{path} is not a text file.")))
    }

    /// Writes (or with `None` deletes) a file an agent may write.
    pub(crate) fn write(
        &self,
        path: &str,
        text: Option<&str>,
        allow_code: bool,
    ) -> Result<String, BlokError> {
        let path = policy::clean(path).map_err(|why| refused("invalid_path", why))?;
        policy::writable(&path, self.known(&path), allow_code)
            .map_err(|why| refused("not_writable", why))?;
        if text.is_some_and(|t| t.len() > policy::MAX_FILE) {
            return Err(refused(
                "file_too_large",
                format!("{path} is over 512 KiB."),
            ));
        }
        if let Some(text) = text {
            crate::inside::write(&self.app(), &path, text)?;
        } else {
            let file = crate::inside::guard(&self.app(), &path)?;
            if !file.is_file() {
                return Err(refused("no_such_file", format!("The draft has no {path}.")));
            }
            std::fs::remove_file(file).map_err(|e| cli_io("delete the file", &e))?;
        }
        Ok(path)
    }

    pub(crate) fn changes(&self) -> Result<Vec<Change>, BlokError> {
        let (app, base) = (self.app(), self.dir.join("base"));
        let paths: BTreeSet<String> = files(&app, &BTreeSet::new())?
            .into_iter()
            .chain(files(&base, &BTreeSet::new())?)
            .collect();
        let mut changes = Vec::new();
        for path in paths {
            let (before, after) = (content(&base.join(&path))?, content(&app.join(&path))?);
            if before != after {
                changes.push(Change {
                    path,
                    before,
                    after,
                });
            }
        }
        Ok(changes)
    }

    /// The changes line by line, but for the files that came whole from a catalog or a block: those
    /// are named, since what a person has to read is what the agent wrote. The manifests that tell
    /// them apart are no file an agent writes.
    pub(crate) fn review(&self) -> Result<String, BlokError> {
        let mut out = String::new();
        let mut ready: BTreeMap<String, usize> = BTreeMap::new();
        let origins = self.origins()?;
        for change in self.changes()? {
            let hash = change.after.as_deref().map(blok_registry::compute_digest);
            let origin = origins
                .get(&change.path)
                .filter(|(_, own)| hash.as_ref().is_some_and(|h| h.to_string() == *own));
            if let Some((name, _)) = origin.filter(|_| change.before.is_none()) {
                *ready.entry(name.clone()).or_default() += 1;
            } else if !change.path.starts_with("blocks/") && !carried(&change.path) {
                out.push_str(&change.diff());
            }
        }
        for (name, files) in ready {
            let _ = writeln!(out, "Ready-made, as published: {name}, {files} file(s).");
        }
        Ok(out)
    }

    /// Each file a block or a connector brought: what brought it and the digest it came with.
    pub(crate) fn origins(&self) -> Result<BTreeMap<String, (String, String)>, BlokError> {
        let mut found = BTreeMap::new();
        for path in self.files()?.iter().filter(|p| p.starts_with("blocks/")) {
            let manifest: Value = content(&self.app().join(path))?
                .and_then(|raw| serde_json::from_slice(&raw).ok())
                .unwrap_or_default();
            let name = manifest["name"].as_str().unwrap_or(path);
            for (file, digest) in manifest["files"].as_object().into_iter().flatten() {
                let digest = digest.as_str().unwrap_or_default().to_owned();
                found.insert(file.clone(), (name.to_owned(), digest));
            }
        }
        Ok(found)
    }

    pub(crate) fn discard(&self) -> Result<(), BlokError> {
        std::fs::remove_dir_all(&self.dir).map_err(|e| cli_io("delete the draft", &e))
    }

    /// The files that are not in `root` as they were when the draft was made, among the ones it
    /// changes.
    fn conflicts_in(root: &Path, changes: &[Change]) -> Result<Vec<String>, BlokError> {
        let mut found = Vec::new();
        for change in changes {
            let now = content(&crate::inside::guard(root, &change.path)?)?;
            if now != change.before && now != change.after {
                found.push(change.path.clone());
            }
        }
        Ok(found)
    }

    /// The files the project changed since the draft was made, among the ones the draft changes.
    pub(crate) fn conflicts(&self, changes: &[Change]) -> Result<Vec<String>, BlokError> {
        Self::conflicts_in(&self.project, changes)
    }

    /// Brings the draft's files into the project, all or none.
    pub(crate) fn apply(&self) -> Result<Vec<Change>, BlokError> {
        self.write_to(&self.project, "the project")
    }

    /// Brings the draft's files into `root`, a checkout of the project the person knows as `place`,
    /// all or none.
    pub(crate) fn write_to(&self, root: &Path, place: &str) -> Result<Vec<Change>, BlokError> {
        let changes = self.changes()?;
        let conflicts = Self::conflicts_in(root, &changes)?;
        if !conflicts.is_empty() {
            return Err(refused(
                "draft_conflict",
                format!(
                    "These files are not in {place} as they were when the draft was made, so nothing was changed: {}. Take what you want by hand from {}, or ask the agent for a new draft.",
                    conflicts.join(", "),
                    self.app().display()
                ),
            ));
        }
        for change in &changes {
            Self::put(root, &change.path, change.after.as_deref())?;
        }
        Ok(changes)
    }

    /// Puts back what the draft changed, all or none: a file somebody changed after it was applied
    /// keeps all of it as it is.
    pub(crate) fn undo(&self) -> Result<Result<Vec<Change>, Vec<String>>, BlokError> {
        let changes = self.changes()?;
        let conflicts = self.conflicts(&changes)?;
        if !conflicts.is_empty() {
            return Ok(Err(conflicts));
        }
        for change in &changes {
            Self::put(&self.project, &change.path, change.before.as_deref())?;
        }
        Ok(Ok(changes))
    }

    /// Makes the `path` of `root` hold `bytes`; `None`: there is no such file, nor the folders
    /// only it was in.
    fn put(root: &Path, path: &str, bytes: Option<&[u8]>) -> Result<(), BlokError> {
        let file = crate::inside::guard(root, path)?;
        if let Some(bytes) = bytes {
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent).map_err(|e| cli_io("make a folder", &e))?;
            }
            return std::fs::write(&file, bytes).map_err(|e| cli_io("write a file", &e));
        }
        if file.exists() {
            std::fs::remove_file(&file).map_err(|e| cli_io("delete a file", &e))?;
        }
        let folders = Path::new(path).ancestors().skip(1);
        for folder in folders.filter(|folder| !folder.as_os_str().is_empty()) {
            // Refused for one that holds something else.
            if std::fs::remove_dir(root.join(folder)).is_err() {
                break;
            }
        }
        Ok(())
    }

    /// Keeps only the files the draft changes: the rest of the project is no longer needed once
    /// it was applied.
    pub(crate) fn shrink(&self) -> Result<(), BlokError> {
        let changed: BTreeSet<String> = self.changes()?.into_iter().map(|c| c.path).collect();
        for side in [self.app(), self.dir.join("base")] {
            for path in files(&side, &BTreeSet::new())? {
                if !changed.contains(&path) {
                    std::fs::remove_file(side.join(&path))
                        .map_err(|e| cli_io("shrink the draft", &e))?;
                }
            }
            // What a check left in `.blok/`.
            let left = std::fs::read_dir(side.join(".blok"));
            for entry in left.into_iter().flatten().flatten() {
                let path = entry.path();
                let rel = format!(".blok/{}", entry.file_name().to_string_lossy());
                if path.is_dir() && !carried(&rel) {
                    std::fs::remove_dir_all(path).map_err(|e| cli_io("shrink the draft", &e))?;
                }
            }
        }
        Ok(())
    }
}

/// The digest of what a draft changes.
pub(crate) fn digest(changes: &[Change]) -> String {
    let mut hash = Sha256::new();
    for change in changes {
        for part in [Some(change.path.as_bytes()), change.after.as_deref()] {
            hash.update(part.map_or(u64::MAX, |p| p.len() as u64).to_be_bytes());
            hash.update(part.unwrap_or_default());
        }
    }
    hash.finalize().iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

pub(crate) fn list(project: &Path) -> Result<Vec<String>, BlokError> {
    let Ok(entries) = std::fs::read_dir(crate::inside::guard(project, FOLDER)?) else {
        return Ok(Vec::new());
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().join("draft.json").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Ok(names)
}

fn content(path: &Path) -> Result<Option<Vec<u8>>, BlokError> {
    match path.symlink_metadata() {
        Ok(found) if found.is_file() => std::fs::read(path)
            .map(Some)
            .map_err(|e| cli_io("read a file", &e)),
        _ => Ok(None),
    }
}

fn copy(from: &Path, to: &Path) -> Result<(), BlokError> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| cli_io("make a folder", &e))?;
    }
    std::fs::copy(from, to)
        .map(drop)
        .map_err(|e| cli_io(&format!("copy {}", from.display()), &e))
}

/// What `blokctl` keeps of the files it brought, to join the next release's with a person's edits
/// (ADR 0033), and the hidden files it writes. They are part of a change, or a block added in a
/// draft would lose what its next upgrade starts from; nobody reads or writes them by hand here.
const CARRIED: [&str; 6] = [
    ".blok/blocks-base",
    ".blok/managed-base",
    ".blok/upgrade",
    ".blok/deploy.json",
    ".dockerignore",
    ".github",
];

/// Whether `rel` is one of them, inside one, or a folder on the way to one.
pub(crate) fn carried(rel: &str) -> bool {
    let within = |outer: &str, inner: &str| {
        let rest = inner.strip_prefix(outer);
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    CARRIED
        .iter()
        .any(|own| within(own, rel) || within(rel, own))
}

/// Every file under `root` a draft may hold, but the `ignored`, by its path with `/`. A link is
/// never followed.
fn files(root: &Path, ignored: &BTreeSet<String>) -> Result<Vec<String>, BlokError> {
    let mut found = Vec::new();
    walk(root, root, ignored, &mut found)?;
    found.sort();
    Ok(found)
}

fn walk(
    root: &Path,
    dir: &Path,
    ignored: &BTreeSet<String>,
    found: &mut Vec<String>,
) -> Result<(), BlokError> {
    let entries = std::fs::read_dir(dir).map_err(|e| cli_io("read the project", &e))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let (Ok(rel), Ok(kind)) = (path.strip_prefix(root), entry.file_type()) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        let own = carried(&rel);
        if ignored.contains(&rel) && !own {
            continue;
        }
        if kind.is_dir() && (own || !policy::hidden(&format!("{rel}/x"))) {
            walk(root, &path, ignored, found)?;
        } else if kind.is_file() && (own || !policy::hidden(&rel)) {
            found.push(rel);
        }
        if found.len() > MAX_FILES {
            let message = format!(
                "{} has over {MAX_FILES} files: is it a BLOK project?",
                root.display()
            );
            return Err(refused("project_too_large", message));
        }
    }
    Ok(())
}

/// What git ignores under `root`, folders whole; nothing outside a repository.
fn ignored(root: &Path) -> BTreeSet<String> {
    let listed = std::process::Command::new("git")
        .args([
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ])
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success());
    let Some(out) = listed else {
        return BTreeSet::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(|path| path.trim_end_matches('/').to_owned())
        .collect()
}
