//! The project as `serve` found it, for its history (BLOK-449): the workflows with their text and
//! their lines, the contracts, and the hash of every other file, with the text of the few a Studio
//! with no folder shows the app by (BLOK-558). Only what is in the project's folder for everybody to
//! read: no variable, no connection, no `.env`.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::SqlGateway;
use blok_engine::releases::{Part, PartKind, ReleaseAbout, Releases};
use blok_server::studio_api::WorkflowSources;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::commands::dev_generation::Generation;
use crate::commands::release_notes::CURRENT;
use crate::project::BlokProjectConfig;

/// Who published it, where there is no Git to ask: `blokctl cloud deploy` puts it in the upload.
pub(crate) const ABOUT_FILE: &str = ".blok/release.json";
/// The folders whose files make the project, apart from `workflows/`.
const FOLDERS: [&str; 9] = [
    "alerts",
    "dashboards",
    "nodes",
    "queries",
    "migrations",
    "schemas",
    "templates",
    "locks",
    "client",
];
/// What the project is set to, and what its connectors say of themselves.
const FILES: [&str; 2] = ["blok.json", "blok.lock"];

/// Whether a release keeps the text of the file `path`: a Studio outside the app shows it.
fn is_read_elsewhere(path: &str) -> bool {
    let dashboard = path.strip_prefix("dashboards/");
    let name = dashboard.and_then(|file| file.strip_suffix(".json"));
    FILES.contains(&path) || name.is_some_and(|name| !name.contains('/'))
}

/// What a project is made of, read while the server already answers.
pub(crate) struct Project {
    folder: std::path::PathBuf,
    version: Option<String>,
    workflows: Vec<(String, Workflow)>,
    sources: WorkflowSources,
    contracts: Arc<Vec<NodeContract>>,
}

impl Project {
    pub(crate) fn of(folder: &Path, config: &BlokProjectConfig, generation: &Generation) -> Self {
        Self {
            folder: folder.to_path_buf(),
            version: Some(config.version.clone()).filter(|version| !version.is_empty()),
            workflows: generation.workflows.clone(),
            sources: generation.reader.sources().clone(),
            contracts: Arc::clone(&generation.contracts),
        }
    }

    /// Writes this project as a release unless it is the last one. The app never waits for it.
    pub(crate) fn record(self, sql: Arc<dyn SqlGateway>, now_ms: i64) {
        tokio::spawn(async move {
            let read = tokio::task::spawn_blocking(move || (self.about(), self.parts())).await;
            let Ok((about, parts)) = read else { return };
            match Releases::new(sql).record(&about, &parts, now_ms).await {
                Ok(Some(number)) => eprintln!("blok: this is release {number} of the project"),
                Ok(None) => {}
                Err(err) => eprintln!(
                    "blok: the project's history did not get this release: {}",
                    err.message
                ),
            }
        });
    }

    fn about(&self) -> ReleaseAbout {
        let made = named(&|name| std::env::var(name).ok())
            .or_else(|| from_git(&self.folder))
            .or_else(|| from_file(&self.folder))
            .unwrap_or_default();
        ReleaseAbout {
            version: self.version.clone(),
            blok: Some(CURRENT.to_owned()),
            ..made
        }
    }

    pub(crate) fn parts(&self) -> Vec<Part> {
        let mut parts: Vec<Part> = self
            .workflows
            .iter()
            .map(|(id, workflow)| self.workflow(id, workflow))
            .collect();
        let mut files = BTreeMap::new();
        for folder in FOLDERS {
            hashes(&self.folder, Path::new(folder), &mut files);
        }
        for file in FILES {
            if let Ok(bytes) = std::fs::read(self.folder.join(file)) {
                files.insert(file.to_owned(), hash(&bytes));
            }
        }
        parts.extend(self.nodes(&mut files));
        parts.extend(files.into_iter().map(|(path, hash)| Part {
            kind: PartKind::File,
            about: json!({ "hash": hash }),
            body: self.text(&path).map(|text| json!({ "text": text })),
            id: path,
        }));
        parts
    }

    fn text(&self, path: &str) -> Option<String> {
        is_read_elsewhere(path).then(|| std::fs::read_to_string(self.folder.join(path)).ok())?
    }

    fn workflow(&self, id: &str, workflow: &Workflow) -> Part {
        let source = self.sources.get(id);
        let text = source.and_then(|source| {
            let text = std::fs::read_to_string(self.folder.join(&source.file)).ok()?;
            // Edited since it loaded: what ran is only in `definition`.
            (super::migrate::checksum(&text) == source.hash).then_some(text)
        });
        let mut body = json!({ "definition": workflow, "text": text });
        if let Some(source) = source {
            body["lines"] = json!(source.lines);
            body["added"] = json!(source.added);
        }
        Part {
            kind: PartKind::Workflow,
            id: id.to_owned(),
            about: source.map_or_else(
                || json!({}),
                |source| json!({ "file": source.file, "language": source.language }),
            ),
            body: Some(body),
        }
    }

    /// The project's own nodes, each with the hash of its folder, whose files leave `files`.
    fn nodes(&self, files: &mut BTreeMap<String, String>) -> Vec<Part> {
        let contract_files = files.keys().filter(|file| file.ends_with(".contract.json"));
        let mut found: Vec<(String, String)> = contract_files
            .filter_map(|file| {
                let text = std::fs::read_to_string(self.folder.join(file)).ok()?;
                let id = serde_json::from_str::<Value>(&text).ok()?["id"]
                    .as_str()?
                    .to_owned();
                Some((id, file.clone()))
            })
            .collect();
        // The deepest folder first: a node in the folder of another is not a file of that one.
        found.sort_by_key(|(_, file)| std::cmp::Reverse(file.matches('/').count()));
        let mut nodes = Vec::new();
        for (id, file) in found {
            let folder = file.rsplit_once('/').map_or("", |(folder, _)| folder);
            let inside = format!("{folder}/");
            let mut code = Sha256::new();
            files.retain(|path, hash| {
                if !path.starts_with(&inside) {
                    return true;
                }
                // Its tests are not what runs.
                if !path.ends_with(".test.json") && !path.ends_with(".contract.json") {
                    code.update(format!("{path}\n{hash}\n"));
                }
                false
            });
            let contract = self.contracts.iter().find(|contract| contract.id == id);
            nodes.push(Part {
                kind: PartKind::Node,
                id,
                about: json!({ "file": file, "code": hex(&code.finalize()) }),
                body: contract.map(|contract| json!({ "contract": contract })),
            });
        }
        nodes
    }
}

/// The hash of each file under `folder`, by its path with `/`.
fn hashes(root: &Path, folder: &Path, out: &mut BTreeMap<String, String>) {
    let entries = std::fs::read_dir(root.join(folder)).into_iter().flatten();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // `.env` and what an editor or a package manager leaves are nobody's code.
        if name.starts_with('.') || name.ends_with(".secret.json") || name == "node_modules" {
            continue;
        }
        let path = folder.join(&name);
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => hashes(root, &path, out),
            Ok(kind) if kind.is_file() => {
                if let Ok(bytes) = std::fs::read(root.join(&path)) {
                    let parts: Vec<_> = path.iter().map(|part| part.to_string_lossy()).collect();
                    out.insert(parts.join("/"), hash(&bytes));
                }
            }
            _ => {}
        }
    }
}

fn hash(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    })
}

/// What a CI that builds the image says of it.
fn named(var: &dyn Fn(&str) -> Option<String>) -> Option<ReleaseAbout> {
    let given = |name: &str| var(name).filter(|value| !value.is_empty());
    let commit = given("BLOK_RELEASE_COMMIT")?;
    Some(ReleaseAbout {
        commit: Some(commit),
        by: given("BLOK_RELEASE_BY"),
        message: given("BLOK_RELEASE_MESSAGE"),
        ..ReleaseAbout::default()
    })
}

/// The commit the folder is on: its author by name, never by address.
pub(crate) fn from_git(folder: &Path) -> Option<ReleaseAbout> {
    let said = git(
        folder,
        &["log", "-1", "--format=%H%x00%an%x00%s", "--", "."],
    )
    .ok()?;
    let mut said = said.trim_end().split('\0').map(str::to_owned);
    Some(ReleaseAbout {
        commit: said.next().filter(|commit| !commit.is_empty()),
        by: said.next(),
        message: said.next(),
        ..ReleaseAbout::default()
    })
    .filter(|about| about.commit.is_some())
}

fn from_file(folder: &Path) -> Option<ReleaseAbout> {
    let text = std::fs::read_to_string(folder.join(ABOUT_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

/// What `git` prints, or what it says went wrong.
pub(crate) fn git(folder: &Path, args: &[&str]) -> Result<String, BlokError> {
    let failed = |why: String| BlokError::unexpected(why, "studio.history");
    let ran = Command::new("git").args(args).current_dir(folder).output();
    let ran = ran.map_err(|err| failed(format!("git did not run: {err}")))?;
    if !ran.status.success() {
        let why = String::from_utf8_lossy(&ran.stderr).trim().to_owned();
        return Err(failed(why));
    }
    Ok(String::from_utf8_lossy(&ran.stdout).into_owned())
}
