//! Hex packages for Elixir handlers (ADR 0042): the worker calls `Mix.install(deps, lockfile:)`.
//!
//! `.blok/build/elixir/` holds `deps.json` (the merged `uses.packages`), `mix.lock` (copied from
//! `locks/elixir/`), `archives/` (Hex itself, `MIX_ARCHIVES`) and `mix/` (`MIX_INSTALL_DIR`: the
//! fetched and compiled packages). A build installs them once; each worker then finds them
//! installed and starts offline. The worker shim does the Mix work in every mode, so the build
//! and the worker compute the same install id.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use blok_domain::BlokError;

use super::{DepsBackend, Plan, Wanted};
use crate::polyglot::build::{self, Tree};
use crate::polyglot::{PolyHandler, PolyLang};

const LANG: PolyLang = PolyLang::Elixir;
const MANIFEST: &str = "deps.json";
const LOCK: &str = "mix.lock";
/// The worker shim, run as a script for its Mix modes.
const SHIM: &str = "worker.exs";
/// `MIX_INSTALL_DIR`, inside the build dir: what `blokctl build --out` and the image carry.
pub(crate) const INSTALL_DIR: &str = "mix";

/// The Elixir backend: Hex names, Mix version requirements, `mix.lock`.
#[derive(Debug)]
pub struct ElixirDeps;

pub static ELIXIR: ElixirDeps = ElixirDeps;

impl DepsBackend for ElixirDeps {
    fn lang(&self) -> PolyLang {
        LANG
    }

    /// A Hex package name: a lowercase letter, then lowercase letters, digits and `_`.
    fn accepts_name(&self, name: &str) -> bool {
        let mut chars = name.chars();
        chars.next().is_some_and(|c| c.is_ascii_lowercase())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    }

    fn check_version(&self, _name: &str, version: &str) -> Result<(), String> {
        let clauses = version
            .split(" or ")
            .flat_map(|alt| alt.split(" and "))
            .map(str::trim);
        for clause in clauses {
            check_clause(clause)?;
        }
        Ok(())
    }

    fn lock_files(&self) -> &'static [&'static str] {
        &[LOCK]
    }

    fn write_manifest(&self, build_dir: &Path, wanted: &[Wanted]) -> Result<(), String> {
        std::fs::create_dir_all(build_dir).map_err(|e| e.to_string())?;
        std::fs::write(build_dir.join(MANIFEST), manifest(wanted)).map_err(|e| e.to_string())
    }

    fn resolve(&self, build_dir: &Path) -> Result<Vec<PathBuf>, String> {
        run_shim(build_dir, "--blok-resolve")?;
        Ok(vec![build_dir.join(LOCK)])
    }

    fn install_frozen(&self, build_dir: &Path) -> Result<(), String> {
        run_shim(build_dir, "--blok-install")
    }

    /// Nothing ahead of the stage's `blokctl build`, which installs from the copied lock.
    fn docker_install(&self) -> &'static str {
        "true"
    }

    fn cache_env(&self, cache_root: &Path) -> Vec<(String, String)> {
        let at = |dir: &str| cache_root.join(dir).display().to_string();
        vec![
            ("MIX_HOME".to_owned(), at("mix")),
            ("HEX_HOME".to_owned(), at("hex")),
        ]
    }
}

/// `~> 1.4`, `>= 1.0.0`, `1.4.5`: an optional operator and a version.
fn check_clause(clause: &str) -> Result<(), String> {
    let version = ["~>", ">=", "<=", "==", "!=", ">", "<"]
        .iter()
        .find_map(|op| clause.strip_prefix(op))
        .unwrap_or(clause)
        .trim();
    let (core, pre) = version.split_once('-').unwrap_or((version, ""));
    let parts: Vec<&str> = core.split('.').collect();
    let numeric = parts
        .iter()
        .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
    let pre_ok = pre
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    if numeric && (2..=3).contains(&parts.len()) && pre_ok {
        Ok(())
    } else {
        Err(format!(
            "`{clause}` is not a Mix version requirement (e.g. \"~> 1.4\" or \"1.4.5\")"
        ))
    }
}

/// `{"jason": "~> 1.4"}`, sorted by name: the shim turns it into `[{:jason, "~> 1.4"}]`.
fn manifest(wanted: &[Wanted]) -> String {
    let map: BTreeMap<&str, &str> = wanted
        .iter()
        .map(|w| (w.name.as_str(), w.version.as_str()))
        .collect();
    serde_json::to_string(&map).unwrap_or_default()
}

/// Runs the worker shim, written as `worker.exs`, in one of its Mix modes inside `build_dir`, with
/// the backend's cache env.
fn run_shim(build_dir: &Path, mode: &str) -> Result<(), String> {
    let dir = build_dir.to_str().ok_or("non-UTF8 build dir")?;
    std::fs::write(
        build_dir.join(SHIM),
        crate::polyglot::scripted::ELIXIR_WORKER,
    )
    .map_err(|e| format!("write {SHIM}: {e}"))?;
    super::run_tool(LANG, build_dir, "elixir", &[SHIM, mode, dir]).map(|_| ())
}

/// Installs the Hex packages the Elixir handlers declare into `build_dir` from
/// `locks/elixir/mix.lock` ([`Plan`]) and returns the dir the worker loads them from, or `None`
/// when they declare none (the worker then starts exactly as before). An unchanged lock reinstalls
/// nothing; a changed one wipes `mix/` first, since `Mix.install` keys an install by the package
/// list, not by the lock.
pub(crate) async fn prepare(
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<Option<PathBuf>, BlokError> {
    let Some(plan) = Plan::for_build(LANG, build_dir, handlers).await? else {
        let _ = std::fs::remove_file(build_dir.join(build::HASH_FILE));
        return Ok(None);
    };
    let mut tree = Tree::default();
    tree.file(SHIM, crate::polyglot::scripted::ELIXIR_WORKER);
    tree.file("packages.digest", plan.digest.clone());
    let hash = build::fingerprint(LANG, &tree, &[])?;
    if !build::is_fresh(build_dir, &hash, &build_dir.join(INSTALL_DIR)) {
        build::write_tree(LANG, build_dir, &[INSTALL_DIR], &tree)?;
        plan.apply(build_dir).await?;
        build::mark_fresh(LANG, build_dir, &hash)?;
    }
    Ok(Some(build_dir.to_path_buf()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_names_and_mix_requirements() {
        assert!(ELIXIR.accepts_name("jason"));
        assert!(ELIXIR.accepts_name("phoenix_html"));
        assert!(!ELIXIR.accepts_name("github.com/google/uuid"));
        assert!(!ELIXIR.accepts_name("com.stripe:stripe-java"));
        assert!(!ELIXIR.accepts_name("Jason"));
        for ok in [
            "~> 1.4",
            "1.4.5",
            ">= 1.0.0 and < 2.0.0",
            "~> 1.0 or ~> 2.0",
            "2.0.0-rc.1",
        ] {
            assert_eq!(ELIXIR.check_version("x", ok), Ok(()), "{ok}");
        }
        for bad in ["", "^1.4", "latest", "~> 1", "1.x"] {
            assert!(ELIXIR.check_version("x", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_manifest_is_sorted() {
        let wanted = |name: &str| Wanted {
            name: name.to_owned(),
            version: "~> 1.0".to_owned(),
            node_id: "a@1".to_owned(),
        };
        let list = [wanted("plug"), wanted("jason")];
        assert_eq!(manifest(&list), r#"{"jason":"~> 1.0","plug":"~> 1.0"}"#);
    }
}
