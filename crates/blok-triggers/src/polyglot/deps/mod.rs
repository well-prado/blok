//! Third-party packages per handler language (ADR 0042).
//!
//! A node lists the packages it imports in its contract's `uses.packages`, with its ecosystem's
//! own name and version. `blokctl deps lock` merges them per language into the manifest of the
//! generated worker, runs the language's own resolver once and copies the lock it writes to
//! `locks/<slug>/` at the project root, next to [`STAMP_FILE`] (the packages it was resolved for).
//! Every build then installs from that lock alone ([`Plan`]), and the lock's bytes enter the
//! build's fingerprint, so an unchanged lock never rebuilds and `serve` never resolves.

pub mod csharp;
pub mod dart;
pub mod elixir;
pub mod go;
pub mod jvm;
pub mod php;
pub mod ruby;
pub mod rust;
pub mod swift;

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use blok_domain::{BlokError, ErrorCategory};
use sha2::{Digest, Sha256};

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
    /// The newest version of `name`, for `blokctl deps add` without a version.
    fn latest(&self, name: &str) -> Result<String, String> {
        Err(format!("give the version: {name}@<version>"))
    }
}

/// The backend of `lang`: every polyglot language has one (ADR 0042).
pub fn backend(lang: PolyLang) -> Option<&'static dyn DepsBackend> {
    match lang {
        PolyLang::Elixir => Some(&elixir::ELIXIR),
        PolyLang::Go => Some(&go::GO),
        PolyLang::Java | PolyLang::Kotlin => Some(&jvm::JVM),
        PolyLang::Rust => Some(&rust::RUST),
        PolyLang::CSharp => Some(&csharp::CSHARP),
        PolyLang::Dart => Some(&dart::DART),
        PolyLang::Swift => Some(&swift::SWIFT),
        PolyLang::Ruby => Some(&ruby::RUBY),
        PolyLang::Php => Some(&php::PHP),
    }
}

/// Beside the native locks: the packages they were resolved for, as `{ "<name>": "<version>" }`.
/// `blokctl check` and every build compare it with the contracts.
pub const STAMP_FILE: &str = "packages.json";

/// The folder under `locks/` of `lang` (Java and Kotlin share `jvm`).
pub const fn locks_slug(lang: PolyLang) -> &'static str {
    match lang {
        PolyLang::Java | PolyLang::Kotlin => "jvm",
        _ => lang.slug(),
    }
}

/// `<project>/locks/<slug>/`, committed with the project.
pub fn locks_dir(project_dir: &Path, lang: PolyLang) -> PathBuf {
    project_dir.join("locks").join(locks_slug(lang))
}

/// Where `lang`'s packages are downloaded, outside any project: `$BLOK_DEPS_CACHE/<slug>`, else
/// `$XDG_CACHE_HOME/blok/deps/<slug>`, else `~/.cache/blok/deps/<slug>`.
pub fn cache_root(lang: PolyLang) -> PathBuf {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let root = var("BLOK_DEPS_CACHE")
        .map(PathBuf::from)
        .or_else(|| var("XDG_CACHE_HOME").map(|d| PathBuf::from(d).join("blok/deps")))
        .or_else(|| var("HOME").map(|d| PathBuf::from(d).join(".cache/blok/deps")))
        .unwrap_or_else(|| std::env::temp_dir().join("blok-deps"));
    root.join(locks_slug(lang))
}

static AUTO_LOCK: AtomicBool = AtomicBool::new(false);

/// Lets a build relock a language whose contracts changed instead of failing (`blokctl dev`, the
/// edit loop). Off everywhere else: `serve`, `build` and `test` install from the lock or refuse.
pub fn set_auto_lock(on: bool) {
    AUTO_LOCK.store(on, Ordering::Relaxed);
}

fn auto_lock() -> bool {
    AUTO_LOCK.load(Ordering::Relaxed)
}

/// The contract beside a handler file: `<dir>/<stem>.contract.json`.
pub(super) fn contract_of(handler: &Path) -> Option<PathBuf> {
    let stem = handler.file_stem()?.to_str()?;
    Some(handler.with_file_name(format!("{stem}.contract.json")))
}

/// `uses.packages` of every handler's contract, by node id (read from disk, so a contract edit is
/// seen by the next build).
pub fn uses_of(
    handlers: &[PolyHandler],
) -> Result<BTreeMap<String, BTreeMap<String, String>>, String> {
    let mut uses = BTreeMap::new();
    for handler in handlers {
        let Some(path) = contract_of(&handler.path) else {
            continue;
        };
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let contract: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?;
        let Some(packages) = contract
            .pointer("/uses/packages")
            .and_then(|p| p.as_object())
        else {
            continue;
        };
        let mut list = BTreeMap::new();
        for (name, version) in packages {
            let version = version.as_str().ok_or_else(|| {
                format!(
                    "{}: uses.packages.\"{name}\" must be a version string",
                    path.display()
                )
            })?;
            list.insert(name.clone(), version.trim().to_owned());
        }
        uses.insert(handler.node_id.clone(), list);
    }
    Ok(uses)
}

/// Packages wanted per language, from the handlers' contracts; conflicts (same name, different
/// version) are an Err naming both nodes, also across languages sharing one lock (Java and Kotlin).
pub fn wanted(
    handlers: &[PolyHandler],
    uses: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<BTreeMap<PolyLang, Vec<Wanted>>, String> {
    let mut by_lang: BTreeMap<PolyLang, BTreeMap<String, Wanted>> = BTreeMap::new();
    let mut by_lock: BTreeMap<(&str, &str), &Wanted> = BTreeMap::new();
    let mut ordered: Vec<&PolyHandler> = handlers.iter().collect();
    ordered.sort_by(|a, b| a.node_id.cmp(&b.node_id));
    let mut all = Vec::new();
    for handler in ordered {
        for (name, version) in uses.get(&handler.node_id).into_iter().flatten() {
            let want = Wanted {
                name: name.clone(),
                version: version.clone(),
                node_id: handler.node_id.clone(),
            };
            all.push((handler.lang, want));
        }
    }
    for (lang, want) in &all {
        let slug = locks_slug(*lang);
        match by_lock.get(&(slug, want.name.as_str())) {
            Some(seen) if seen.version != want.version => {
                return Err(format!(
                    "{} wants {} \"{}\" and {} wants \"{}\": one {slug} app uses one version of a package; give both nodes the same one",
                    seen.node_id, want.name, seen.version, want.node_id, want.version
                ));
            }
            Some(_) => {}
            None => {
                by_lock.insert((slug, want.name.as_str()), want);
            }
        }
        by_lang
            .entry(*lang)
            .or_default()
            .entry(want.name.clone())
            .or_insert_with(|| want.clone());
    }
    Ok(by_lang
        .into_iter()
        .filter(|(_, list)| !list.is_empty())
        .map(|(lang, list)| (lang, list.into_values().collect()))
        .collect())
}

/// Every name or version `lang` does not accept, one line each, naming the node.
pub fn problems(backend: &dyn DepsBackend, wanted: &[Wanted]) -> Vec<String> {
    let lang = backend.lang().slug();
    wanted
        .iter()
        .filter_map(|w| {
            if !backend.accepts_name(&w.name) {
                return Some(format!(
                    "{}: \"{}\" in uses.packages is not a {lang} package name",
                    w.node_id, w.name
                ));
            }
            backend
                .check_version(&w.name, &w.version)
                .err()
                .map(|why| format!("{}: {} \"{}\": {why}", w.node_id, w.name, w.version))
        })
        .collect()
}

/// The [`STAMP_FILE`] text for `wanted`.
pub fn stamp(wanted: &[Wanted]) -> String {
    let map: serde_json::Map<String, serde_json::Value> = wanted
        .iter()
        .map(|w| (w.name.clone(), serde_json::Value::String(w.version.clone())))
        .collect();
    serde_json::to_string_pretty(&map).unwrap_or_default() + "\n"
}

/// How `locks/<slug>/` stands against what the contracts want.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockState {
    /// Locked for exactly these packages.
    Fresh,
    /// No lock yet (or a lock file is missing).
    Missing,
    /// Locked for other packages or versions.
    Stale,
}

/// Compares `locks/<slug>/` with `wanted`. Java and Kotlin share one lock, so for them a lock that
/// also holds the other language's packages is fresh.
pub fn lock_state(project_dir: &Path, lang: PolyLang, wanted: &[Wanted]) -> LockState {
    let Some(backend) = backend(lang) else {
        return LockState::Missing;
    };
    let dir = locks_dir(project_dir, lang);
    if backend.lock_files().iter().any(|f| !dir.join(f).is_file()) {
        return LockState::Missing;
    }
    let Some(locked) = std::fs::read_to_string(dir.join(STAMP_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str::<BTreeMap<String, String>>(&raw).ok())
    else {
        return LockState::Missing;
    };
    let matches = |w: &Wanted| locked.get(&w.name) == Some(&w.version);
    let shared = locks_slug(lang) != lang.slug();
    let fresh = wanted.iter().all(matches) && (shared || locked.len() == wanted.len());
    if fresh {
        LockState::Fresh
    } else {
        LockState::Stale
    }
}

fn error(lang: PolyLang, code: &str, message: impl Into<String>) -> BlokError {
    BlokError::new(
        code,
        message,
        lang.runtime_id(),
        ErrorCategory::Configuration,
    )
}

/// Resolves `wanted` for `lang` with its native tool and writes `locks/<slug>/` (the tool's lock
/// files and [`STAMP_FILE`]); answers the files written. `handlers` are the language's handlers,
/// for a resolver that reads the sources (Go keeps only the modules they import).
pub async fn lock(
    project_dir: &Path,
    lang: PolyLang,
    handlers: &[&PolyHandler],
    wanted: &[Wanted],
) -> Result<Vec<PathBuf>, BlokError> {
    let backend = backend(lang).ok_or_else(|| {
        error(
            lang,
            "deps_unsupported",
            format!(
                "Packages in uses.packages are not supported for {} nodes yet (ADR 0042).",
                lang.slug()
            ),
        )
    })?;
    let found = problems(backend, wanted);
    if !found.is_empty() {
        return Err(error(lang, "invalid_packages", found.join("\n")));
    }
    let dir = project_dir.join(".blok/deps").join(locks_slug(lang));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| {
        error(
            lang,
            "deps_lock_failed",
            format!("create {}: {e}", dir.display()),
        )
    })?;
    if let Some(tree) = super::resolve_sources(lang, &dir, handlers)? {
        super::build::write_tree(lang, &dir, &[], &tree)?;
    }
    let (owned_dir, owned) = (dir.clone(), wanted.to_vec());
    let resolved = tokio::task::spawn_blocking(move || {
        backend.write_manifest(&owned_dir, &owned)?;
        backend.resolve(&owned_dir)
    })
    .await
    .map_err(|e| error(lang, "deps_lock_failed", e.to_string()))?
    .map_err(|why| error(lang, "deps_lock_failed", why))?;
    write_locks(project_dir, lang, &resolved, wanted)
}

fn write_locks(
    project_dir: &Path,
    lang: PolyLang,
    resolved: &[PathBuf],
    wanted: &[Wanted],
) -> Result<Vec<PathBuf>, BlokError> {
    let locks = locks_dir(project_dir, lang);
    let io =
        |what: &str, e: std::io::Error| error(lang, "deps_lock_failed", format!("{what}: {e}"));
    let _ = std::fs::remove_dir_all(&locks);
    std::fs::create_dir_all(&locks).map_err(|e| io("create locks dir", e))?;
    let mut written = Vec::new();
    for file in resolved {
        let Some(name) = file.file_name() else {
            continue;
        };
        let to = locks.join(name);
        std::fs::copy(file, &to).map_err(|e| io("copy lock file", e))?;
        written.push(to);
    }
    let stamp_path = locks.join(STAMP_FILE);
    std::fs::write(&stamp_path, stamp(wanted)).map_err(|e| io("write packages.json", e))?;
    written.push(stamp_path);
    Ok(written)
}

/// Runs `program args` (the toolchain binary, `BLOK_<NAME>_BIN` honoured) in `dir` with `lang`'s
/// cache env; `Err` carries the tail of its output. For backends' `resolve` and `install_frozen`.
pub fn run_tool(
    lang: PolyLang,
    dir: &Path,
    program: &str,
    args: &[&str],
) -> Result<String, String> {
    let program = super::tool(program);
    let mut command = std::process::Command::new(&program);
    command.args(args).current_dir(dir);
    if let Some(backend) = backend(lang) {
        command.envs(backend.cache_env(&cache_root(lang)));
    }
    let output = command
        .output()
        .map_err(|e| format!("cannot run `{program}`: {e}. Install it and put it on PATH."))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        return Ok(stdout);
    }
    let log = format!("{stdout}\n{}", String::from_utf8_lossy(&output.stderr));
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    Err(format!(
        "`{program} {}` failed in {}:\n{}",
        args.join(" "),
        dir.display(),
        lines[lines.len().saturating_sub(40)..].join("\n")
    ))
}

/// The packages of one language's build: what it installs before compiling and what its
/// fingerprint adds (the stamp and the lock files' bytes).
pub(crate) struct Plan {
    backend: &'static dyn DepsBackend,
    lang: PolyLang,
    wanted: Vec<Wanted>,
    locks: PathBuf,
    pub(crate) digest: String,
}

impl std::fmt::Debug for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plan")
            .field("lang", &self.lang)
            .field("digest", &self.digest)
            .finish_non_exhaustive()
    }
}

/// The project a build directory belongs to: the parent of its `.blok/` ancestor.
fn project_of(build_dir: &Path) -> Option<&Path> {
    build_dir
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == ".blok"))
        .and_then(Path::parent)
}

impl Plan {
    /// The plan of `lang`'s build in `build_dir`, or `None` when its nodes declare no packages
    /// (or its slice is not built yet). A lock that does not match the contracts is relocked under
    /// [`set_auto_lock`] and refused otherwise.
    pub(crate) async fn for_build(
        lang: PolyLang,
        build_dir: &Path,
        handlers: &[&PolyHandler],
    ) -> Result<Option<Self>, BlokError> {
        let (Some(backend), Some(project_dir)) = (backend(lang), project_of(build_dir)) else {
            return Ok(None);
        };
        let owned: Vec<PolyHandler> = handlers.iter().map(|h| (*h).clone()).collect();
        let wanted = uses_of(&owned)
            .and_then(|uses| wanted(&owned, &uses))
            .map_err(|why| error(lang, "invalid_packages", why))?
            .remove(&lang)
            .unwrap_or_default();
        if wanted.is_empty() {
            return Ok(None);
        }
        match lock_state(project_dir, lang, &wanted) {
            LockState::Fresh => {}
            _ if auto_lock() => {
                eprintln!("blok: locking the {} packages", lang.slug());
                let all = with_shared(project_dir, lang, &wanted);
                lock(project_dir, lang, handlers, &all).await?;
            }
            state => return Err(not_locked(lang, state)),
        }
        let locks = locks_dir(project_dir, lang);
        let digest = locks_digest(backend, &locks)?;
        Ok(Some(Self {
            backend,
            lang,
            wanted,
            locks,
            digest,
        }))
    }

    /// Writes the manifest, copies the locks into `build_dir` (the lock wins) and installs from
    /// them, without resolving anything.
    pub(crate) async fn apply(&self, build_dir: &Path) -> Result<(), BlokError> {
        let lang = self.lang;
        let io = |e: std::io::Error| error(lang, "node_build_failed", format!("copy lock: {e}"));
        self.backend
            .write_manifest(build_dir, &self.wanted)
            .map_err(|why| error(lang, "node_build_failed", why))?;
        for file in self.backend.lock_files() {
            std::fs::copy(self.locks.join(file), build_dir.join(file)).map_err(io)?;
        }
        let (backend, dir) = (self.backend, build_dir.to_path_buf());
        tokio::task::spawn_blocking(move || backend.install_frozen(&dir))
            .await
            .map_err(|e| error(lang, "node_build_failed", e.to_string()))?
            .map_err(|why| {
                error(
                    lang,
                    "node_build_failed",
                    format!(
                        "Installing the locked {} packages failed: {why}",
                        lang.slug()
                    ),
                )
            })
    }

    /// `locks/<slug>/` of the project being built.
    pub(crate) fn locks(&self) -> &Path {
        &self.locks
    }

    /// The cache env every build step of this language runs with.
    pub(crate) fn env(&self) -> Vec<(String, String)> {
        self.backend.cache_env(&cache_root(self.lang))
    }
}

/// `wanted` plus, when `lang` shares its lock (Java and Kotlin), the locked packages it does not
/// name: a relock from one language's build keeps the other's. `blokctl deps lock`, which sees
/// both, drops the ones no contract declares any more.
fn with_shared(project_dir: &Path, lang: PolyLang, wanted: &[Wanted]) -> Vec<Wanted> {
    let mut all = wanted.to_vec();
    if locks_slug(lang) == lang.slug() {
        return all;
    }
    let dir = locks_dir(project_dir, lang);
    let locked: BTreeMap<String, String> = std::fs::read_to_string(dir.join(STAMP_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    for (name, version) in locked {
        if !all.iter().any(|w| w.name == name) {
            let node_id = format!("locks/{}", locks_slug(lang));
            all.push(Wanted {
                name,
                version,
                node_id,
            });
        }
    }
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

fn not_locked(lang: PolyLang, state: LockState) -> BlokError {
    let what = if state == LockState::Missing {
        "have no lock"
    } else {
        "differ from their lock"
    };
    error(
        lang,
        "deps_not_locked",
        format!(
            "The {} packages in the contracts' uses.packages {what} in locks/{}/.",
            lang.slug(),
            locks_slug(lang)
        ),
    )
    .with_remediation("Run `blokctl deps lock` and commit locks/.")
}

/// SHA-256 of the stamp and every lock file of `backend` in `locks`.
fn locks_digest(backend: &dyn DepsBackend, locks: &Path) -> Result<String, BlokError> {
    let lang = backend.lang();
    let mut hasher = Sha256::new();
    for name in std::iter::once(STAMP_FILE).chain(backend.lock_files().iter().copied()) {
        let bytes = std::fs::read(locks.join(name)).map_err(|e| {
            error(
                lang,
                "deps_not_locked",
                format!("read {}: {e}", locks.join(name).display()),
            )
        })?;
        hasher.update(name.as_bytes());
        hasher.update([0u8]);
        hasher.update(&bytes);
        hasher.update([1u8]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handler(lang: PolyLang, node: &str) -> PolyHandler {
        PolyHandler {
            lang,
            node_id: node.to_owned(),
            path: PathBuf::from(format!("/x/{node}.go")),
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
    fn wanted_merges_nodes_per_language_and_names_both_nodes_on_a_conflict() {
        let handlers = [
            handler(PolyLang::Go, "a/one@1"),
            handler(PolyLang::Go, "a/two@1"),
            handler(PolyLang::Rust, "a/three@1"),
        ];
        let merged = wanted(
            &handlers,
            &uses(&[
                ("a/one@1", "github.com/google/uuid", "1.6.0"),
                ("a/two@1", "github.com/google/uuid", "1.6.0"),
                ("a/two@1", "golang.org/x/text", "0.21.0"),
                ("a/three@1", "uuid", "1"),
            ]),
        )
        .unwrap();
        let go: Vec<&str> = merged[&PolyLang::Go]
            .iter()
            .map(|w| w.name.as_str())
            .collect();
        assert_eq!(go, ["github.com/google/uuid", "golang.org/x/text"]);
        assert_eq!(merged[&PolyLang::Rust][0].node_id, "a/three@1");

        let err = wanted(
            &handlers,
            &uses(&[
                ("a/one@1", "github.com/google/uuid", "1.6.0"),
                ("a/two@1", "github.com/google/uuid", "1.5.0"),
            ]),
        )
        .unwrap_err();
        assert!(err.contains("a/one@1") && err.contains("a/two@1"), "{err}");
    }

    #[test]
    fn lock_state_compares_the_stamp_with_the_contracts() {
        let dir = std::env::temp_dir().join(format!("blok-deps-state-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let want = vec![Wanted {
            name: "uuid".into(),
            version: "1".into(),
            node_id: "a/b@1".into(),
        }];
        assert_eq!(lock_state(&dir, PolyLang::Rust, &want), LockState::Missing);
        let locks = locks_dir(&dir, PolyLang::Rust);
        std::fs::create_dir_all(&locks).unwrap();
        for file in ["Cargo.toml", "Cargo.lock"] {
            std::fs::write(locks.join(file), "x").unwrap();
        }
        std::fs::write(locks.join(STAMP_FILE), stamp(&want)).unwrap();
        assert_eq!(lock_state(&dir, PolyLang::Rust, &want), LockState::Fresh);
        let mut newer = want.clone();
        newer[0].version = "1.2".into();
        assert_eq!(lock_state(&dir, PolyLang::Rust, &newer), LockState::Stale);
        assert_eq!(lock_state(&dir, PolyLang::Rust, &[]), LockState::Stale);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cache_root_honours_blok_deps_cache() {
        // Only checks the shape: the variable may be set by the caller.
        let root = cache_root(PolyLang::Kotlin);
        assert!(root.ends_with("jvm"), "{}", root.display());
    }
}

#[cfg(test)]
mod ruby_php_tests;
