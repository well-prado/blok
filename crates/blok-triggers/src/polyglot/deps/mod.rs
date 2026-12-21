//! Third-party packages per handler language (ADR 0042).
//!
//! A node lists the packages it imports in its contract's `uses.packages`. Per language, every
//! node's list is merged into a manifest written into the worker's build tree, the language's own
//! resolver writes its lock, the lock is committed under `locks/<slug>/` at the project root, and
//! every install after that is frozen to the lock.

pub mod php;
pub mod ruby;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::BlokError;
use sha2::{Digest, Sha256};

use super::{PolyHandler, PolyLang, build};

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
        PolyLang::Ruby => Some(&ruby::RUBY),
        PolyLang::Php => Some(&php::PHP),
        _ => None,
    }
}

/// Packages wanted per language, from the handlers' contracts; conflicts (same name, different
/// version) are an Err naming both nodes. `uses` maps a node id to its `uses.packages`.
pub fn wanted(
    handlers: &[PolyHandler],
    uses: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<BTreeMap<PolyLang, Vec<Wanted>>, String> {
    let mut merged: BTreeMap<PolyLang, BTreeMap<String, Wanted>> = BTreeMap::new();
    for handler in handlers {
        let Some(packages) = uses.get(&handler.node_id) else {
            continue;
        };
        let lang = merged.entry(handler.lang).or_default();
        for (name, version) in packages {
            let entry = Wanted {
                name: name.clone(),
                version: version.trim().to_owned(),
                node_id: handler.node_id.clone(),
            };
            match lang.get(name) {
                Some(seen) if seen.version != entry.version => {
                    return Err(format!(
                        "{} asks for {name} \"{}\" and {} for \"{}\": declare the same version in both contracts",
                        seen.node_id, seen.version, entry.node_id, entry.version
                    ));
                }
                Some(_) => {}
                None => {
                    lang.insert(name.clone(), entry);
                }
            }
        }
    }
    Ok(merged
        .into_iter()
        .map(|(lang, by_name)| (lang, by_name.into_values().collect()))
        .filter(|(_, list): &(PolyLang, Vec<Wanted>)| !list.is_empty())
        .collect())
}

/// `uses.packages` of each handler's contract (`<stem>.contract.json` beside the handler file).
pub fn uses_of(handlers: &[&PolyHandler]) -> BTreeMap<String, BTreeMap<String, String>> {
    handlers
        .iter()
        .filter_map(|handler| {
            let stem = handler.path.file_stem()?.to_str()?;
            let contract = handler.path.with_file_name(format!("{stem}.contract.json"));
            let raw = std::fs::read_to_string(contract).ok()?;
            let value: serde_json::Value = serde_json::from_str(&raw).ok()?;
            let packages = value.pointer("/uses/packages")?.as_object()?;
            let list = packages
                .iter()
                .filter_map(|(name, v)| Some((name.clone(), v.as_str()?.to_owned())))
                .collect();
            Some((handler.node_id.clone(), list))
        })
        .collect()
}

/// Where the locks of `lang` are committed: `<project>/locks/<slug>/`.
pub fn locks_dir(project_dir: &Path, lang: PolyLang) -> PathBuf {
    project_dir.join("locks").join(lang.slug())
}

/// Per-user download cache of `lang`: `~/.cache/blok/deps/<slug>/`.
pub fn cache_root(lang: PolyLang) -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("blok").join("deps").join(lang.slug())
}

/// Fingerprint of the installed packages, next to them in the build dir.
pub const DEPS_HASH_FILE: &str = ".blok-deps-hash";

/// Makes the packages of `lang` ready in `build_dir` (`.blok/build/<slug>/` of the project):
/// writes the manifest, relocks when the committed lock no longer covers it (copying the new
/// lock back to `locks/<slug>/`), installs from the lock and records the fingerprint. True when
/// the handlers declare packages; false (and nothing done) when they declare none.
pub(super) async fn prepare(
    lang: PolyLang,
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<bool, BlokError> {
    let Some(backend) = backend(lang) else {
        return Ok(false);
    };
    let owned: Vec<PolyHandler> = handlers.iter().map(|h| (*h).clone()).collect();
    let wanted = wanted(&owned, &uses_of(handlers)).map_err(|e| fail(lang, e))?;
    let Some(list) = wanted.get(&lang).filter(|list| !list.is_empty()) else {
        return Ok(false);
    };
    check_entries(backend, list)?;
    let Some(project_dir) = build_dir.ancestors().nth(3).map(Path::to_path_buf) else {
        return Err(fail(
            lang,
            format!("{} has no project", build_dir.display()),
        ));
    };
    let job = Install {
        backend,
        build_dir: build_dir.to_path_buf(),
        locks: locks_dir(&project_dir, lang),
        wanted: list.clone(),
    };
    tokio::task::spawn_blocking(move || job.run())
        .await
        .map_err(|e| fail(lang, format!("package install task: {e}")))?
        .map_err(|e| fail(lang, e))?;
    Ok(true)
}

fn check_entries(backend: &dyn DepsBackend, list: &[Wanted]) -> Result<(), BlokError> {
    let lang = backend.lang();
    for entry in list {
        if !backend.accepts_name(&entry.name) {
            return Err(fail(
                lang,
                format!(
                    "{}: \"{}\" in uses.packages is not a {} package name",
                    entry.node_id,
                    entry.name,
                    lang.slug()
                ),
            ));
        }
        backend
            .check_version(&entry.name, &entry.version)
            .map_err(|why| fail(lang, format!("{}: {}: {why}", entry.node_id, entry.name)))?;
    }
    Ok(())
}

fn fail(lang: PolyLang, message: impl Into<String>) -> BlokError {
    build::error(lang, "node_build_failed", message)
}

/// One install of a language's packages, run off the async runtime (the tools block).
struct Install {
    backend: &'static dyn DepsBackend,
    build_dir: PathBuf,
    locks: PathBuf,
    wanted: Vec<Wanted>,
}

impl Install {
    fn run(&self) -> Result<(), String> {
        let io = |what: &str, e: std::io::Error| format!("{what}: {e}");
        std::fs::create_dir_all(&self.build_dir).map_err(|e| io("create build dir", e))?;
        self.backend.write_manifest(&self.build_dir, &self.wanted)?;
        for name in self.backend.lock_files() {
            let committed = self.locks.join(name);
            let local = self.build_dir.join(name);
            if committed.is_file() {
                std::fs::copy(&committed, &local).map_err(|e| io("copy lock", e))?;
            } else if local.exists() {
                std::fs::remove_file(&local).map_err(|e| io("remove stale lock", e))?;
            }
        }
        let before = self.fingerprint();
        if std::fs::read_to_string(self.build_dir.join(DEPS_HASH_FILE)).is_ok_and(|h| h == before) {
            return Ok(());
        }
        for lock in self.backend.resolve(&self.build_dir)? {
            let Some(name) = lock.file_name() else {
                continue;
            };
            let committed = self.locks.join(name);
            let bytes = std::fs::read(&lock).map_err(|e| io("read lock", e))?;
            if std::fs::read(&committed).ok().as_deref() != Some(bytes.as_slice()) {
                std::fs::create_dir_all(&self.locks).map_err(|e| io("create locks dir", e))?;
                std::fs::write(&committed, &bytes).map_err(|e| io("write lock", e))?;
            }
        }
        self.backend.install_frozen(&self.build_dir)?;
        std::fs::write(self.build_dir.join(DEPS_HASH_FILE), self.fingerprint())
            .map_err(|e| io("write deps hash", e))
    }

    /// SHA-256 of the language, the merged package list and the bytes of each lock in the build dir.
    fn fingerprint(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.backend.lang().slug().as_bytes());
        for entry in &self.wanted {
            hasher.update([0u8]);
            hasher.update(entry.name.as_bytes());
            hasher.update([1u8]);
            hasher.update(entry.version.as_bytes());
        }
        for name in self.backend.lock_files() {
            hasher.update([2u8]);
            hasher.update(std::fs::read(self.build_dir.join(name)).unwrap_or_default());
        }
        hasher
            .finalize()
            .iter()
            .fold(String::with_capacity(64), |mut hex, b| {
                let _ = write!(hex, "{b:02x}");
                hex
            })
    }
}

/// Runs a resolver or installer in `dir` with `env`, returning its combined output on failure.
pub(crate) fn run_tool(
    dir: &Path,
    program: &str,
    args: &[&str],
    env: &[(String, String)],
) -> Result<String, String> {
    let output = std::process::Command::new(program)
        .args(args)
        .current_dir(dir)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .output()
        .map_err(|e| {
            format!("Cannot run `{program}`: {e}. Install it and make sure it is on PATH.")
        })?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        return Ok(stdout);
    }
    let log = format!("{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(40)..].join("\n");
    Err(format!(
        "`{program} {}` failed in {}:\n{tail}",
        args.join(" "),
        dir.display()
    ))
}

#[cfg(test)]
mod tests;
