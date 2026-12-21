//! Third-party packages per handler language (ADR 0042).

pub mod elixir;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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
        PolyLang::Elixir => Some(&elixir::ELIXIR),
        _ => None,
    }
}

/// Packages wanted per language, from the handlers' contracts; conflicts (same name, different version) are an Err naming both nodes.
pub fn wanted(
    handlers: &[PolyHandler],
    uses: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<BTreeMap<PolyLang, Vec<Wanted>>, String> {
    let mut by_lang: BTreeMap<PolyLang, BTreeMap<String, Wanted>> = BTreeMap::new();
    for handler in handlers {
        let Some(packages) = uses.get(&handler.node_id) else {
            continue;
        };
        let merged = by_lang.entry(handler.lang).or_default();
        for (name, version) in packages {
            if let Some(backend) = backend(handler.lang) {
                check_entry(backend, &handler.node_id, name, version)?;
            }
            match merged.get(name) {
                Some(seen) if seen.version != *version => {
                    return Err(format!(
                        "{} package `{name}`: {} wants `{}`, {} wants `{version}`; use one version",
                        handler.lang.slug(),
                        seen.node_id,
                        seen.version,
                        handler.node_id
                    ));
                }
                Some(_) => {}
                None => {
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
        }
    }
    Ok(by_lang
        .into_iter()
        .filter(|(_, list)| !list.is_empty())
        .map(|(lang, list)| (lang, list.into_values().collect()))
        .collect())
}

fn check_entry(
    backend: &dyn DepsBackend,
    node_id: &str,
    name: &str,
    version: &str,
) -> Result<(), String> {
    let lang = backend.lang().slug();
    if !backend.accepts_name(name) {
        return Err(format!(
            "{node_id}: `{name}` is not a {lang} package name (uses.packages)"
        ));
    }
    backend
        .check_version(name, version)
        .map_err(|why| format!("{node_id}: {lang} package `{name}` `{version}`: {why}"))
}

/// `uses.packages` of each handler's contract (`<stem>.contract.json` beside it), by node id.
pub fn contract_packages(
    handlers: &[PolyHandler],
) -> Result<BTreeMap<String, BTreeMap<String, String>>, String> {
    let mut out = BTreeMap::new();
    for handler in handlers {
        let Some(contract) = contract_path(&handler.path) else {
            continue;
        };
        let Ok(raw) = std::fs::read_to_string(&contract) else {
            continue;
        };
        let value: serde_json::Value =
            serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", contract.display()))?;
        let Some(packages) = value.pointer("/uses/packages").and_then(|p| p.as_object()) else {
            continue;
        };
        let packages = packages
            .iter()
            .filter_map(|(name, v)| v.as_str().map(|v| (name.clone(), v.to_owned())))
            .collect();
        out.insert(handler.node_id.clone(), packages);
    }
    Ok(out)
}

fn contract_path(handler: &Path) -> Option<PathBuf> {
    let stem = handler.file_stem()?.to_str()?;
    Some(handler.with_file_name(format!("{stem}.contract.json")))
}

/// Where the locks of `lang` are committed: `<project>/locks/<slug>/`.
pub fn locks_dir(project_dir: &Path, lang: PolyLang) -> PathBuf {
    project_dir.join("locks").join(lang.slug())
}

/// The project of a build dir `<project>/.blok/build/<slug>`.
pub fn project_of(build_dir: &Path) -> Option<&Path> {
    build_dir.parent()?.parent()?.parent()
}

/// The per-user package cache of `lang`: `~/.cache/blok/deps/<slug>` (`$XDG_CACHE_HOME` first).
pub fn cache_root(lang: PolyLang) -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("blok").join("deps").join(lang.slug())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handler(lang: PolyLang, node_id: &str) -> PolyHandler {
        PolyHandler {
            lang,
            node_id: node_id.to_owned(),
            path: PathBuf::from(format!("/p/nodes/v1/{node_id}/x.ex")),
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
    fn packages_merge_per_language_and_a_conflict_names_both_nodes() {
        let handlers = [
            handler(PolyLang::Elixir, "a@1"),
            handler(PolyLang::Elixir, "b@1"),
        ];
        let same = uses(&[("a@1", "jason", "~> 1.4"), ("b@1", "jason", "~> 1.4")]);
        let merged = wanted(&handlers, &same);
        let list = merged
            .as_ref()
            .map(|m| m.get(&PolyLang::Elixir).map(Vec::len));
        assert_eq!(list, Ok(Some(1)));

        let clash = uses(&[("a@1", "jason", "~> 1.4"), ("b@1", "jason", "~> 1.3")]);
        let err = wanted(&handlers, &clash).err().unwrap_or_default();
        assert!(err.contains("a@1") && err.contains("b@1"), "{err}");
    }

    #[test]
    fn a_name_of_another_ecosystem_is_refused() {
        let handlers = [handler(PolyLang::Elixir, "a@1")];
        let bad = uses(&[("a@1", "github.com/google/uuid", "1.6.0")]);
        assert!(wanted(&handlers, &bad).is_err());
    }
}
