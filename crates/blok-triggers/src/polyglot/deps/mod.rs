//! Third-party packages per handler language (ADR 0042).
//!
//! A node lists the packages it imports in its contract (`uses.packages`); the worker build of its
//! language merges them into the generated manifest, installs them from the lock committed under
//! `locks/<slug>/` at the project root (frozen), and hashes the lock into the build fingerprint.

pub mod csharp;
pub mod dart;
pub mod swift;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use blok_domain::BlokError;

use super::build;
use super::{PolyHandler, PolyLang};

/// One package a node declares in `uses.packages`, with the node that asked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub name: String,
    pub version: String,
    pub node_id: String,
}

/// What one language needs to resolve, install and freeze its packages.
pub trait DepsBackend: Sync {
    fn lang(&self) -> PolyLang;
    /// Whether `name` is a package name of this ecosystem (Go module path, crate, gem...).
    fn accepts_name(&self, name: &str) -> bool;
    /// `Err(why)` when the version syntax is not allowed (e.g. a range where an exact pin is required).
    fn check_version(&self, name: &str, version: &str) -> Result<(), String>;
    /// The lock files committed under `locks/<slug>/` (file names only).
    fn lock_files(&self) -> &'static [&'static str];
    /// Writes the manifest into the generated build tree `build_dir` for `wanted` (merged, sorted).
    fn write_manifest(&self, build_dir: &Path, wanted: &[Wanted]) -> Result<(), String>;
    /// Runs the native resolver in `build_dir` and returns the lock files it wrote (to copy to locks/<slug>/).
    fn resolve(&self, build_dir: &Path) -> Result<Vec<PathBuf>, String>;
    /// Frozen install from the locks already copied into `build_dir` (no resolution).
    fn install_frozen(&self, build_dir: &Path) -> Result<(), String>;
    /// Dockerfile lines for this language's build stage, run after the locks are copied to /app/locks/<slug>/.
    fn docker_install(&self) -> &'static str;
    /// Env vars pointing the tool's cache under `cache_root` (~/.cache/blok/deps/<slug>).
    fn cache_env(&self, cache_root: &Path) -> Vec<(String, String)>;
}

/// The backend of `lang`, or `None` while its slice is not built.
pub fn backend(lang: PolyLang) -> Option<&'static dyn DepsBackend> {
    match lang {
        PolyLang::CSharp => Some(&csharp::CSHARP),
        PolyLang::Dart => Some(&dart::DART),
        PolyLang::Swift => Some(&swift::SWIFT),
        _ => None,
    }
}

/// Packages wanted per language, from the handlers' contracts; conflicts (same name, different
/// version) are an Err naming both nodes. `uses` maps a node id to its `uses.packages`.
pub fn wanted(
    handlers: &[PolyHandler],
    uses: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<BTreeMap<PolyLang, Vec<Wanted>>, String> {
    let mut out: BTreeMap<PolyLang, Vec<Wanted>> = BTreeMap::new();
    for handler in handlers {
        let (Some(backend), Some(packages)) = (backend(handler.lang), uses.get(&handler.node_id))
        else {
            continue;
        };
        for (name, version) in packages {
            check_one(backend, &handler.node_id, name, version)?;
            let list = out.entry(handler.lang).or_default();
            if let Some(other) = list
                .iter()
                .find(|w| &w.name == name && &w.version != version)
            {
                return Err(format!(
                    "{name} is wanted at \"{}\" by {} and at \"{version}\" by {}: use one version",
                    other.version, other.node_id, handler.node_id
                ));
            }
            list.push(Wanted {
                name: name.clone(),
                version: version.clone(),
                node_id: handler.node_id.clone(),
            });
        }
    }
    for list in out.values_mut() {
        list.sort_by(|a, b| (&a.name, &a.node_id).cmp(&(&b.name, &b.node_id)));
        list.dedup();
    }
    Ok(out)
}

fn check_one(
    backend: &dyn DepsBackend,
    node_id: &str,
    name: &str,
    version: &str,
) -> Result<(), String> {
    let slug = backend.lang().slug();
    if !backend.accepts_name(name) {
        return Err(format!(
            "{node_id}: \"{name}\" in uses.packages is not a {slug} package name"
        ));
    }
    backend
        .check_version(name, version)
        .map_err(|why| format!("{node_id}: {name} \"{version}\": {why}"))
}

/// `uses.packages` of each handler's contract (`<stem>.contract.json` beside the handler file),
/// by node id. A handler without a readable contract wants nothing.
pub fn contract_packages(handlers: &[PolyHandler]) -> BTreeMap<String, BTreeMap<String, String>> {
    handlers
        .iter()
        .filter_map(|handler| {
            let stem = handler.path.file_stem()?.to_str()?;
            let contract = handler.path.with_file_name(format!("{stem}.contract.json"));
            let raw = std::fs::read_to_string(contract).ok()?;
            let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
            let packages: BTreeMap<String, String> =
                serde_json::from_value(value.pointer("/uses/packages")?.clone()).ok()?;
            (!packages.is_empty()).then(|| (handler.node_id.clone(), packages))
        })
        .collect()
}

/// `locks/<slug>/` at the project root, where the language's lock files are committed.
pub fn lock_dir(project_dir: &Path, lang: PolyLang) -> PathBuf {
    project_dir.join("locks").join(lang.slug())
}

/// `~/.cache/blok/deps/<slug>` (`$XDG_CACHE_HOME/blok/deps/<slug>` when set): the per-user
/// download cache, outside every project.
pub fn cache_root(lang: PolyLang) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    Some(base.join("blok").join("deps").join(lang.slug()))
}

/// The cache variables of `backend`, empty when there is no home directory.
pub(super) fn cache_vars(backend: &dyn DepsBackend) -> Vec<(String, String)> {
    cache_root(backend.lang()).map_or_else(Vec::new, |root| backend.cache_env(&root))
}

/// The packages of one language's worker build, with the committed lock files.
pub(super) struct BuildDeps {
    pub backend: &'static dyn DepsBackend,
    pub wanted: Vec<Wanted>,
    /// `(file name, contents)` of every lock file, copied into the build tree (and so its fingerprint).
    pub locks: Vec<(String, String)>,
}

impl BuildDeps {
    /// What to tell a user whose frozen install failed.
    pub fn relock_hint(&self) -> String {
        let slug = self.backend.lang().slug();
        format!(
            "locks/{slug}/ does not match the packages the {slug} nodes declare in uses.packages: run `blokctl deps lock --lang {slug}`."
        )
    }
}

/// The packages of the `lang` handlers being built in `build_dir` (`<project>/.blok/build/<slug>`),
/// or `None` when they declare none (the worker then builds exactly as without packages). When
/// `locks/<slug>/` does not exist yet, the packages are resolved once and the lock is written
/// there, as `blokctl deps lock` does.
pub(super) async fn for_build(
    lang: PolyLang,
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<Option<BuildDeps>, BlokError> {
    let Some(backend) = backend(lang) else {
        return Ok(None);
    };
    let owned: Vec<PolyHandler> = handlers.iter().map(|h| (*h).clone()).collect();
    let mut by_lang = wanted(&owned, &contract_packages(&owned))
        .map_err(|why| build::error(lang, "invalid_handler", why))?;
    let Some(wanted) = by_lang.remove(&lang) else {
        return Ok(None);
    };
    let Some(project_dir) = build_dir.ancestors().nth(3) else {
        return Ok(None);
    };
    let locks_at = lock_dir(project_dir, lang);
    let mut locks = read_locks(backend, &locks_at);
    if locks.is_none() {
        lock(backend, build_dir, &wanted, &locks_at).await?;
        // Locking rewrote the manifest: the next build must write the whole tree again.
        let _ = std::fs::remove_file(build_dir.join(build::HASH_FILE));
        locks = read_locks(backend, &locks_at);
    }
    let locks = locks.ok_or_else(|| {
        build::error(
            lang,
            "node_build_failed",
            format!("Resolving wrote no lock in {}", locks_at.display()),
        )
    })?;
    Ok(Some(BuildDeps {
        backend,
        wanted,
        locks,
    }))
}

fn read_locks(backend: &dyn DepsBackend, dir: &Path) -> Option<Vec<(String, String)>> {
    backend
        .lock_files()
        .iter()
        .map(|name| {
            let text = std::fs::read_to_string(dir.join(name)).ok()?;
            Some(((*name).to_owned(), text))
        })
        .collect()
}

/// Writes the manifest of `wanted` in `build_dir`, resolves it with the language's own tool and
/// copies the lock files it wrote to `locks_at`.
pub(super) async fn lock(
    backend: &'static dyn DepsBackend,
    build_dir: &Path,
    wanted: &[Wanted],
    locks_at: &Path,
) -> Result<(), BlokError> {
    let lang = backend.lang();
    let (build_dir, wanted, locks_at) = (
        build_dir.to_path_buf(),
        wanted.to_vec(),
        locks_at.to_path_buf(),
    );
    let work = move || -> Result<(), String> {
        std::fs::create_dir_all(&build_dir).map_err(|e| format!("create build dir: {e}"))?;
        backend.write_manifest(&build_dir, &wanted)?;
        let written = backend.resolve(&build_dir)?;
        std::fs::create_dir_all(&locks_at)
            .map_err(|e| format!("create {}: {e}", locks_at.display()))?;
        for file in written {
            let name = file.file_name().ok_or("lock file without a name")?;
            std::fs::copy(&file, locks_at.join(name))
                .map_err(|e| format!("copy {} to {}: {e}", file.display(), locks_at.display()))?;
        }
        Ok(())
    };
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| format!("lock task: {e}"))
        .and_then(|done| done)
        .map_err(|why| {
            build::error(
                lang,
                "node_build_failed",
                format!("Locking the {} packages failed: {why}", lang.slug()),
            )
        })
}

/// Runs `program args` in `dir` with `envs`, blocking; `Err` carries the tail of its output.
pub(super) fn run_tool(
    dir: &Path,
    program: &str,
    args: &[&str],
    envs: &[(String, String)],
) -> Result<String, String> {
    let output = std::process::Command::new(program)
        .args(args)
        .envs(envs.iter().map(|(k, v)| (k, v)))
        .current_dir(dir)
        .output()
        .map_err(|e| format!("cannot run `{program}`: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        return Ok(stdout);
    }
    let log = format!("{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(40)..].join("\n");
    Err(format!("`{program} {}` failed:\n{tail}", args.join(" ")))
}

/// Writes `contents` to `build_dir/rel`, creating its folder.
pub(super) fn write_file(build_dir: &Path, rel: &str, contents: &str) -> Result<(), String> {
    let dest = build_dir.join(rel);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    std::fs::write(&dest, contents).map_err(|e| format!("write {}: {e}", dest.display()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::{PolyHandler, PolyLang, wanted};

    fn handler(lang: PolyLang, node: &str) -> PolyHandler {
        PolyHandler {
            lang,
            node_id: node.to_owned(),
            path: PathBuf::from(format!("/p/nodes/v1/{node}/{node}.x")),
            types: None,
        }
    }

    fn uses(entries: &[(&str, &str, &str)]) -> BTreeMap<String, BTreeMap<String, String>> {
        let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for (node, name, version) in entries {
            out.entry((*node).to_owned())
                .or_default()
                .insert((*name).to_owned(), (*version).to_owned());
        }
        out
    }

    #[test]
    fn two_nodes_wanting_one_package_at_two_versions_fail_naming_both() {
        let handlers = [handler(PolyLang::Dart, "a"), handler(PolyLang::Dart, "b")];
        let err = wanted(
            &handlers,
            &uses(&[
                ("a", "collection", "^1.18.0"),
                ("b", "collection", "^1.19.0"),
            ]),
        )
        .unwrap_err();
        assert!(err.contains("by a") && err.contains("by b"), "{err}");
    }

    #[test]
    fn packages_are_grouped_by_language_and_checked_against_it() {
        let handlers = [handler(PolyLang::CSharp, "a"), handler(PolyLang::Dart, "b")];
        let got = wanted(
            &handlers,
            &uses(&[
                ("a", "Humanizer.Core", "2.14.1"),
                ("b", "collection", "^1.19.0"),
            ]),
        )
        .unwrap();
        assert_eq!(got[&PolyLang::CSharp][0].name, "Humanizer.Core");
        assert_eq!(got[&PolyLang::Dart][0].node_id, "b");
        let err = wanted(
            &[handler(PolyLang::Swift, "s")],
            &uses(&[("s", "https://github.com/apple/swift-collections", "^1.1.0")]),
        )
        .unwrap_err();
        assert!(err.contains("exact"), "{err}");
    }
}
