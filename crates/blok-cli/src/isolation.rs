//! Node isolation: a node's code reaches only its own folder and what its contract declares in
//! `"uses"` (shared modules by id, third-party packages by name), so the folder can be copied
//! into another project and work there with exactly what it lists.
//!
//! A shared module is any folder under `nodes/` or `lib/` holding a `module.json`
//! (`{ "id": "orders/lib@1", "uses": { .. } }`); its own code is held to the same rule.
//! `blokctl check` reports what breaks the rule: a warning, unless `blok.json` sets
//! `"isolation": "strict"` (an error) or `"off"`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use blok_domain::{BlokError, NodeUses};
use serde::Deserialize;

use crate::isolation_imports::{
    Import, ImportKind, Lang, NODE_BUILTINS, PYTHON_STDLIB, RUBY_STDLIB, imports, language_of,
};
use crate::project::{LoadedProject, cli_io};

/// Folders never read as a node's own code: dependencies, build output, caches.
const SKIPPED_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "build",
    "dist",
    "vendor",
    "deps",
    "_build",
    "obj",
    "bin",
    "__pycache__",
    ".venv",
    "venv",
    ".git",
    ".build",
    ".dart_tool",
];

/// `module.json`: a shared module's id and what it uses in turn.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModuleFile {
    id: String,
    #[serde(default)]
    uses: NodeUses,
}

/// A folder whose code is held to the rule: a node's, or a shared module's.
#[derive(Debug)]
struct Unit {
    /// `orders/close@1`, or `module orders/lib@1`.
    label: String,
    root: PathBuf,
    uses: NodeUses,
}

/// A shared module found on disk.
#[derive(Debug)]
struct Module {
    id: String,
    root: PathBuf,
}

/// Everything in the project that breaks node isolation, one line each:
/// `nodes/v1/orders/close/close.ts:3: orders/close@1 imports "../lib/order", ..`.
pub fn check_isolation(
    project_dir: &Path,
    loaded: &LoadedProject,
) -> Result<Vec<String>, BlokError> {
    // Paths compare by component: one absolute, symlink-free root for every path read below.
    let given = project_dir;
    let project_dir = &std::fs::canonicalize(given).unwrap_or_else(|_| given.to_path_buf());
    let mut problems = Vec::new();
    let mut modules = Vec::new();
    let mut units = Vec::new();
    for base in ["nodes", "lib"] {
        find_modules(
            project_dir,
            &project_dir.join(base),
            &mut modules,
            &mut units,
            &mut problems,
        )?;
    }
    let mut seen: BTreeMap<&str, &Path> = BTreeMap::new();
    for module in &modules {
        if let Some(first) = seen.insert(&module.id, &module.root) {
            problems.push(format!(
                "{}: module id {} is also {}",
                rel(project_dir, &module.root.join("module.json")),
                module.id,
                rel(project_dir, &first.join("module.json"))
            ));
        }
    }
    units.extend(node_units(given, project_dir, loaded));
    let ctx = Ctx {
        project_dir,
        modules: &modules,
    };
    let mut files = Vec::new();
    for unit in &units {
        check_unit(&ctx, unit, &mut problems)?;
        code_files(&unit.root, &unit.root, &mut files);
    }
    files.sort();
    files.dedup();
    let rel = |file: &Path| rel(project_dir, file);
    problems.extend(crate::isolation_names::repeated_names(&files, rel));
    Ok(problems)
}

/// The shared modules under `dir` by id: each one's folder and the modules it uses.
pub(crate) fn modules_in(dir: &Path) -> BTreeMap<String, (PathBuf, Vec<String>)> {
    let (mut modules, mut units) = (Vec::new(), Vec::new());
    // What cannot be read is a module nobody finds, which the caller reports by its id.
    let _ = find_modules(dir, dir, &mut modules, &mut units, &mut Vec::new());
    let uses = units.into_iter().map(|unit| unit.uses.modules);
    let found = modules.into_iter().zip(uses);
    found.map(|(m, uses)| (m.id, (m.root, uses))).collect()
}

/// The modules the contracts in a node's `folder` declare in `uses`.
pub(crate) fn modules_of_node(folder: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(folder).into_iter().flatten();
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.to_string_lossy().ends_with(".contract.json"))
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .filter_map(|raw| serde_json::from_str::<UsesOnly>(&raw).ok())
        .flat_map(|contract| contract.uses.modules)
        .collect()
}

/// The part of a contract that says what its code uses.
#[derive(Debug, Deserialize)]
struct UsesOnly {
    #[serde(default)]
    uses: NodeUses,
}

/// Each node folder under `nodes/` (a contract's folder), with the union of the `uses` of the
/// contracts it holds.
fn node_units(given: &Path, project_dir: &Path, loaded: &LoadedProject) -> Vec<Unit> {
    let nodes_dir = project_dir.join("nodes");
    let mut by_dir: BTreeMap<PathBuf, Unit> = BTreeMap::new();
    for (id, path) in &loaded.contract_paths {
        let path = project_dir.join(path.strip_prefix(given).unwrap_or(path));
        let (Some(dir), Some(contract)) = (path.parent(), loaded.contracts.get(id)) else {
            continue;
        };
        if !dir.starts_with(&nodes_dir) || dir == nodes_dir {
            continue;
        }
        let unit = by_dir.entry(dir.to_path_buf()).or_insert_with(|| Unit {
            label: String::new(),
            root: dir.to_path_buf(),
            uses: NodeUses::default(),
        });
        if !unit.label.is_empty() {
            unit.label.push_str(", ");
        }
        unit.label.push_str(id);
        for module in &contract.uses.modules {
            if !unit.uses.modules.contains(module) {
                unit.uses.modules.push(module.clone());
            }
        }
        unit.uses.packages.extend(contract.uses.packages.clone());
    }
    by_dir.into_values().collect()
}

fn find_modules(
    project_dir: &Path,
    dir: &Path,
    modules: &mut Vec<Module>,
    units: &mut Vec<Unit>,
    problems: &mut Vec<String>,
) -> Result<(), BlokError> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    let manifest = dir.join("module.json");
    if manifest.is_file() {
        let raw = std::fs::read_to_string(&manifest).map_err(|e| cli_io("read module.json", &e))?;
        match serde_json::from_str::<ModuleFile>(&raw) {
            Ok(file) => {
                modules.push(Module {
                    id: file.id.clone(),
                    root: dir.to_path_buf(),
                });
                units.push(Unit {
                    label: format!("module {}", file.id),
                    root: dir.to_path_buf(),
                    uses: file.uses,
                });
            }
            Err(e) => problems.push(format!(
                "{}: invalid module.json: {e}",
                rel(project_dir, &manifest)
            )),
        }
    }
    let mut subdirs: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_dir() && !skipped(p))
        .collect();
    subdirs.sort();
    for sub in subdirs {
        find_modules(project_dir, &sub, modules, units, problems)?;
    }
    Ok(())
}

fn skipped(dir: &Path) -> bool {
    dir.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| SKIPPED_DIRS.contains(&n))
}

struct Ctx<'a> {
    project_dir: &'a Path,
    modules: &'a [Module],
}

fn check_unit(ctx: &Ctx<'_>, unit: &Unit, problems: &mut Vec<String>) -> Result<(), BlokError> {
    for id in &unit.uses.modules {
        if !ctx.modules.iter().any(|m| &m.id == id) {
            problems.push(format!(
                "{}: {} declares module {id} in uses, and no module.json has that id",
                rel(ctx.project_dir, &unit.root),
                unit.label
            ));
        }
    }
    let local_packages = local_packages(&unit.root);
    let mut files = Vec::new();
    code_files(&unit.root, &unit.root, &mut files);
    for file in files {
        let Some(lang) = language_of(&file) else {
            continue;
        };
        let src = std::fs::read_to_string(&file).map_err(|e| cli_io("read node source", &e))?;
        for import in imports(lang, &src) {
            if let Some(why) = judge(ctx, unit, &local_packages, &file, lang, &import) {
                problems.push(format!(
                    "{}:{}: {} {why}",
                    rel(ctx.project_dir, &file),
                    import.line,
                    unit.label
                ));
            }
        }
    }
    Ok(())
}

/// The unit's source files: its folder and subfolders, less those that are units of their own
/// (another contract's folder or a module) and dependency or build folders.
fn code_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_file() {
            out.push(path);
        } else if path.is_dir() && !skipped(&path) && !is_own_unit(root, &path) {
            code_files(root, &path, out);
        }
    }
}

fn is_own_unit(root: &Path, dir: &Path) -> bool {
    if dir == root {
        return false;
    }
    if dir.join("module.json").is_file() {
        return true;
    }
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.filter_map(Result::ok).any(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.ends_with(".contract.json"))
        })
    })
}

/// Packages the folder declares the way its ecosystem does: `package.json` dependencies and
/// `requirements.txt` lines, besides the contract's `uses.packages`.
fn local_packages(root: &Path) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    if let Ok(raw) = std::fs::read_to_string(root.join("package.json"))
        && let Ok(doc) = serde_json::from_str::<serde_json::Value>(&raw)
    {
        for key in [
            "dependencies",
            "devDependencies",
            "peerDependencies",
            "optionalDependencies",
        ] {
            if let Some(deps) = doc.get(key).and_then(|d| d.as_object()) {
                names.extend(deps.keys().cloned());
            }
        }
    }
    if let Ok(raw) = std::fs::read_to_string(root.join("requirements.txt")) {
        for line in raw.lines().map(str::trim) {
            let name: String = line
                .chars()
                .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
                .collect();
            if !name.is_empty() && !line.starts_with('#') {
                names.insert(name.to_lowercase().replace('-', "_"));
            }
        }
    }
    names
}

/// Why this import breaks isolation, or `None` when it keeps it.
fn judge(
    ctx: &Ctx<'_>,
    unit: &Unit,
    local_packages: &BTreeSet<String>,
    file: &Path,
    lang: Lang,
    import: &Import,
) -> Option<String> {
    let dir = file.parent().unwrap_or(&unit.root);
    match &import.kind {
        ImportKind::Escape(what) => Some(format!(
            "{what}, which reaches outside its folder: import only from the folder or what uses declares"
        )),
        ImportKind::Relative(spec) => judge_path(ctx, unit, &normalize(&dir.join(spec)), spec),
        ImportKind::Absolute(spec) => judge_path(ctx, unit, &normalize(Path::new(spec)), spec),
        ImportKind::Package(name) => judge_package(unit, local_packages, dir, lang, name),
    }
}

fn judge_path(ctx: &Ctx<'_>, unit: &Unit, target: &Path, spec: &str) -> Option<String> {
    // The node's own folder, and the types `blokctl check` generates in `.blok/`.
    if target.starts_with(&unit.root) || target.starts_with(ctx.project_dir.join(".blok")) {
        return None;
    }
    let owner = ctx
        .modules
        .iter()
        .filter(|m| target.starts_with(&m.root))
        .max_by_key(|m| m.root.components().count());
    match owner {
        Some(module) if unit.uses.modules.contains(&module.id) => None,
        Some(module) => Some(format!(
            "imports \"{spec}\" from module {} without declaring it: add \"{}\" to \"uses\".\"modules\"",
            module.id, module.id
        )),
        None => Some(format!(
            "imports \"{spec}\", outside its folder: move that code into the folder, or make its \
             folder a shared module (module.json with an id) and add the id to \"uses\".\"modules\""
        )),
    }
}

fn judge_package(
    unit: &Unit,
    local_packages: &BTreeSet<String>,
    dir: &Path,
    lang: Lang,
    name: &str,
) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    let builtin = match lang {
        Lang::Js => {
            name.starts_with("node:")
                || name.starts_with("bun:")
                || name == "bun"
                || name.starts_with("@blokjs/")
                || NODE_BUILTINS.split_whitespace().any(|b| b == name)
        }
        Lang::Python => {
            PYTHON_STDLIB.split_whitespace().any(|b| b == name)
                || dir.join(format!("{name}.py")).is_file()
                || dir.join(name).is_dir()
                || unit.root.join(format!("{name}.py")).is_file()
                || unit.root.join(name).is_dir()
        }
        Lang::Ruby => RUBY_STDLIB.split_whitespace().any(|b| b == name),
        Lang::Php | Lang::Other => true,
    };
    let declared = unit.uses.packages.contains_key(name)
        || local_packages.contains(name)
        || local_packages.contains(&name.to_lowercase().replace('-', "_"));
    (!builtin && !declared).then(|| {
        format!(
            "imports package \"{name}\", which its contract does not declare: add it to \
             \"uses\".\"packages\" with its version range"
        )
    })
}

/// `a/b/../c/./d` as `a/c/d`, without touching the filesystem.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn rel(project_dir: &Path, path: &Path) -> String {
    let shown = path.strip_prefix(project_dir).unwrap_or(path);
    shown
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}
