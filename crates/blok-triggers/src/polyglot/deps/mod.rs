//! Third-party packages per handler language (ADR 0042).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{PolyHandler, PolyLang};

pub mod jvm;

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
        PolyLang::Java | PolyLang::Kotlin => Some(&jvm::JVM),
        _ => None,
    }
}

/// The folder under `locks/` holding the lock of `lang`: Java and Kotlin share `jvm`.
pub const fn lock_slug(lang: PolyLang) -> &'static str {
    match lang {
        PolyLang::Java | PolyLang::Kotlin => "jvm",
        _ => lang.slug(),
    }
}

/// `locks/<lock slug>/` of the project at `project_dir`.
pub fn locks_dir(project_dir: &Path, lang: PolyLang) -> PathBuf {
    project_dir.join("locks").join(lock_slug(lang))
}

/// The per-user download cache of `lang`: `$XDG_CACHE_HOME` (or `~/.cache`) `/blok/deps/<lock slug>`.
pub fn cache_root(lang: PolyLang) -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("blok").join("deps").join(lock_slug(lang))
}

/// Packages wanted per language, from the handlers' contracts; conflicts (same name, different
/// version) are an Err naming both nodes. Languages sharing a backend (Java and Kotlin) are merged
/// under the backend's language; languages with no backend yet are left out.
pub fn wanted(
    handlers: &[PolyHandler],
    uses: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<BTreeMap<PolyLang, Vec<Wanted>>, String> {
    let mut by_lang: BTreeMap<PolyLang, BTreeMap<String, Wanted>> = BTreeMap::new();
    for handler in handlers {
        let Some(backend) = backend(handler.lang) else {
            continue;
        };
        let Some(packages) = uses.get(&handler.node_id) else {
            continue;
        };
        let merged = by_lang.entry(backend.lang()).or_default();
        for (name, version) in packages {
            if !backend.accepts_name(name) {
                return Err(format!(
                    "{}: `{name}` is not a {} package name",
                    handler.node_id,
                    handler.lang.slug()
                ));
            }
            backend
                .check_version(name, version)
                .map_err(|why| format!("{}: {name}@{version}: {why}", handler.node_id))?;
            if let Some(seen) = merged.get(name) {
                if seen.version != *version {
                    return Err(format!(
                        "{name}: {} asks for {} and {} asks for {version}",
                        seen.node_id, seen.version, handler.node_id
                    ));
                }
                continue;
            }
            merged.insert(
                name.clone(),
                Wanted {
                    name: name.clone(),
                    version: version.clone(),
                    node_id: handler.node_id.clone(),
                },
            );
        }
    }
    Ok(by_lang
        .into_iter()
        .map(|(lang, merged)| (lang, merged.into_values().collect()))
        .collect())
}
