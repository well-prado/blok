//! The source files a handler is made of besides its own (BLOK-656, BLOK-657): those of its
//! language beside it in the node's folder, and those of the shared modules its contract lists in
//! `uses.modules`. Go, Java, Kotlin, Swift and C# compile them with the handler, in its own package
//! or namespace, so two nodes may each have a `helper` and never meet. Rust, Dart, Ruby, PHP and
//! Elixir name them by path in the handler; for Rust and Dart they still decide whether to rebuild.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use blok_domain::BlokError;
use serde_json::Value;

use super::{PolyHandler, PolyLang, build};

/// Folders that never hold a node's own code: dependencies, build output, caches.
const SKIPPED_DIRS: [&str; 6] = [
    "node_modules",
    "target",
    "build",
    "vendor",
    "obj",
    "__pycache__",
];

/// One source file compiled with a handler.
#[derive(Debug)]
pub(super) struct Part {
    /// Its file name without the extension, unique in the handler's package (`helper`, `m0_rates`).
    pub stem: String,
    pub path: PathBuf,
    pub source: String,
}

/// The files compiled with `handler`: the ones beside it, then the declared modules'.
pub(super) fn of(build_dir: &Path, handler: &PolyHandler) -> Result<Vec<Part>, BlokError> {
    let mut parts = Vec::new();
    for path in beside(handler) {
        parts.push(part(handler.lang, "", path)?);
    }
    let wanted = modules_of(&handler.path);
    if wanted.is_empty() {
        return Ok(parts);
    }
    let known = project_of(build_dir).map(modules).unwrap_or_default();
    for (i, folder) in reached(&wanted, &known).iter().enumerate() {
        for path in sources_in(folder, handler.lang) {
            parts.push(part(handler.lang, &format!("m{i}_"), path)?);
        }
    }
    Ok(parts)
}

/// Puts each part in the build tree as `rel` of its stem, its source through `place`, which gives it
/// the handler's package. A compiler's message then names the user's file.
pub(super) fn copy_into(
    tree: &mut build::Tree,
    parts: &[Part],
    rel: impl Fn(&str) -> String,
    place: impl Fn(&str) -> String,
) {
    for part in parts {
        tree.handler_copy(rel(&part.stem), place(&part.source), &part.path);
    }
}

/// `source` followed by its parts' sources: what decides whether the generated types would clash.
pub(super) fn joined(source: &str, parts: &[Part]) -> String {
    let mut all = source.to_owned();
    for part in parts {
        all.push('\n');
        all.push_str(&part.source);
    }
    all
}

/// The modules the contract beside `handler` lists in `uses.modules`.
pub(super) fn modules_of(handler: &Path) -> Vec<String> {
    let contract = super::deps::contract_of(handler).and_then(|path| read_json(&path));
    ids(contract.as_ref())
}

/// What the build of Rust and Dart reads by path: every file in the handlers' folders, and every
/// source of the language under `nodes/` and `lib/`, where the shared modules live.
pub(super) fn read_by_path(
    build_dir: &Path,
    lang: PolyLang,
    handlers: &[&PolyHandler],
) -> BTreeSet<PathBuf> {
    let mut files = BTreeSet::new();
    for folder in handlers.iter().filter_map(|h| h.path.parent()) {
        walk(folder, &mut |path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if !name.ends_with(".test.json") && !name.ends_with(".contract.json") {
                files.insert(path.to_path_buf());
            }
        });
    }
    if let Some(project) = project_of(build_dir) {
        for root in ["nodes", "lib"] {
            walk(&project.join(root), &mut |path| {
                if is_source(path, lang) {
                    files.insert(path.to_path_buf());
                }
            });
        }
    }
    files
}

fn part(lang: PolyLang, prefix: &str, path: PathBuf) -> Result<Part, BlokError> {
    let source = std::fs::read_to_string(&path).map_err(|e| {
        let why = format!("Cannot read {}: {e}", path.display());
        build::error(lang, "invalid_handler", why)
    })?;
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    Ok(Part {
        stem: format!("{prefix}{stem}"),
        source,
        path,
    })
}

/// The files of the handler's language in its folder, less itself and other nodes' handlers.
fn beside(handler: &PolyHandler) -> Vec<PathBuf> {
    let folder = handler.path.parent().unwrap_or(Path::new(""));
    let mut files = sources_in(folder, handler.lang);
    files.retain(|path| {
        *path != handler.path
            && !super::deps::contract_of(path).is_some_and(|contract| contract.is_file())
    });
    files
}

/// The files of `lang` in `folder` itself, by name, less its test files.
fn sources_in(folder: &Path, lang: PolyLang) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder).into_iter().flatten().flatten();
    let mut files: Vec<PathBuf> = entries
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_source(path, lang))
        .filter(|path| {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            !["_test", ".test", "Test", "Tests"]
                .iter()
                .any(|end| stem.ends_with(end))
        })
        .collect();
    files.sort();
    files
}

fn is_source(path: &Path, lang: PolyLang) -> bool {
    let ext = path.extension().and_then(|e| e.to_str());
    ext.is_some_and(|ext| lang.extensions().contains(&ext))
}

/// Calls `found` for every file under `dir`, less hidden ones and dependency or build folders.
fn walk(dir: &Path, found: &mut impl FnMut(&Path)) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let (Ok(kind), false) = (entry.file_type(), name.starts_with('.')) else {
            continue;
        };
        if !kind.is_dir() {
            found(&entry.path());
        } else if !SKIPPED_DIRS.contains(&name.as_ref()) {
            walk(&entry.path(), found);
        }
    }
}

/// The project whose worker is built in `build_dir` (`<project>/.blok/build/<lang>`).
fn project_of(build_dir: &Path) -> Option<&Path> {
    build_dir
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == ".blok"))?
        .parent()
}

/// A shared module's folder and the modules it uses in turn, by id.
type Modules = BTreeMap<String, (PathBuf, Vec<String>)>;

fn modules(project: &Path) -> Modules {
    let mut found = Modules::new();
    for root in ["nodes", "lib"] {
        walk(&project.join(root), &mut |path| {
            if path.file_name().is_some_and(|name| name == "module.json")
                && let (Some(manifest), Some(folder)) = (read_json(path), path.parent())
                && let Some(id) = manifest.get("id").and_then(Value::as_str)
            {
                let uses = ids(Some(&manifest));
                found.insert(id.to_owned(), (folder.to_path_buf(), uses));
            }
        });
    }
    found
}

/// The folders of `wanted` and of what they use; an id no `module.json` has is left to
/// `blokctl check`, which names it.
fn reached(wanted: &[String], known: &Modules) -> Vec<PathBuf> {
    let mut queue: Vec<&String> = wanted.iter().rev().collect();
    let (mut seen, mut folders) = (BTreeSet::new(), Vec::new());
    while let Some(id) = queue.pop() {
        if let (true, Some((folder, uses))) = (seen.insert(id), known.get(id)) {
            folders.push(folder.clone());
            queue.extend(uses.iter().rev());
        }
    }
    folders
}

fn ids(manifest: Option<&Value>) -> Vec<String> {
    let list = manifest
        .and_then(|m| m.pointer("/uses/modules"))
        .and_then(Value::as_array);
    let ids = list.into_iter().flatten().filter_map(Value::as_str);
    ids.map(str::to_owned).collect()
}

fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}
