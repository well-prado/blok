//! Hex packages for Elixir handlers (ADR 0042): the worker calls `Mix.install(deps, lockfile:)`.
//!
//! `.blok/build/elixir/` holds `deps.json` (the merged `uses.packages`), `mix.lock` (from
//! `locks/elixir/`), `archives/` (Hex itself, `MIX_ARCHIVES`) and `mix/` (`MIX_INSTALL_DIR`: the
//! fetched and compiled packages). A build installs them once; each worker then finds them
//! installed and starts offline. The worker shim does the Mix work in every mode, so the build
//! and the worker compute the same install id.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use blok_domain::BlokError;

use super::{DepsBackend, Wanted, cache_root, locks_dir, project_of};
use crate::polyglot::build::{self, Tree};
use crate::polyglot::{PolyHandler, PolyLang, tool};

const LANG: PolyLang = PolyLang::Elixir;
const MANIFEST: &str = "deps.json";
const LOCK: &str = "mix.lock";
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
        run_shim(self, build_dir, "--blok-resolve")?;
        Ok(vec![build_dir.join(LOCK)])
    }

    fn install_frozen(&self, build_dir: &Path) -> Result<(), String> {
        run_shim(self, build_dir, "--blok-install")
    }

    /// Nothing beyond the stage's `blokctl build`, which installs from the copied lock.
    fn docker_install(&self) -> &'static str {
        ""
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

/// Runs the worker shim in one of its Mix modes inside `build_dir`.
fn run_shim(backend: &ElixirDeps, build_dir: &Path, mode: &str) -> Result<(), String> {
    let dir = build_dir.to_str().ok_or("non-UTF8 build dir")?;
    let output = std::process::Command::new(tool("elixir"))
        .args(["-e", crate::polyglot::scripted::ELIXIR_WORKER, mode, dir])
        .envs(backend.cache_env(&cache_root(LANG)))
        .current_dir(build_dir)
        .output()
        .map_err(|e| {
            format!("cannot run `elixir`: {e}. Install Elixir and make sure it is on PATH.")
        })?;
    if output.status.success() {
        return Ok(());
    }
    let log = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(40)..].join("\n");
    Err(format!("Mix.install ({mode}) failed:\n{tail}"))
}

/// Prepares the Hex packages the Elixir handlers declare and returns the build dir the worker
/// installs from, or `None` when they declare none (the worker then starts exactly as before).
/// The lock comes from `locks/elixir/mix.lock`, else from a previous build here (an image's
/// prebuilt worker), else a fresh resolution, which is also written to `locks/elixir/`.
pub(crate) async fn prepare(
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<Option<PathBuf>, BlokError> {
    let fail = |message: String| build::error(LANG, "node_build_failed", message);
    let owned: Vec<PolyHandler> = handlers.iter().map(|h| (*h).clone()).collect();
    let uses = super::contract_packages(&owned).map_err(fail)?;
    let wanted = super::wanted(&owned, &uses)
        .map_err(fail)?
        .remove(&LANG)
        .unwrap_or_default();
    if wanted.is_empty() {
        let _ = std::fs::remove_file(build_dir.join(build::HASH_FILE));
        return Ok(None);
    }
    let dir = build_dir.to_path_buf();
    tokio::task::spawn_blocking(move || install(&dir, &wanted))
        .await
        .map_err(|e| fail(format!("install task: {e}")))?
        .map_err(fail)?;
    Ok(Some(build_dir.to_path_buf()))
}

/// Installs `wanted` into `build_dir` unless its last install had the same manifest and lock.
fn install(build_dir: &Path, wanted: &[Wanted]) -> Result<(), String> {
    let lock = if let Some(lock) = current_lock(build_dir, wanted) {
        lock
    } else {
        ELIXIR.write_manifest(build_dir, wanted)?;
        relock(build_dir)?;
        current_lock(build_dir, wanted)
            .ok_or("the resolved mix.lock does not name every package")?
    };
    let mut tree = Tree::default();
    tree.file(MANIFEST, manifest(wanted));
    tree.file(LOCK, lock);
    tree.file("worker.exs", crate::polyglot::scripted::ELIXIR_WORKER);
    let hash = build::fingerprint(LANG, &tree, &[]).map_err(|e| e.message)?;
    if build::is_fresh(build_dir, &hash, &build_dir.join(INSTALL_DIR)) {
        return Ok(());
    }
    build::write_tree(LANG, build_dir, &[], &tree).map_err(|e| e.message)?;
    ELIXIR.install_frozen(build_dir)?;
    build::mark_fresh(LANG, build_dir, &hash).map_err(|e| e.message)
}

/// The lock to install from, when one covers every wanted package.
fn current_lock(build_dir: &Path, wanted: &[Wanted]) -> Option<String> {
    let committed = project_of(build_dir).map(|p| locks_dir(p, LANG).join(LOCK));
    [committed, Some(build_dir.join(LOCK))]
        .into_iter()
        .flatten()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .find(|lock| covers(lock, wanted))
}

/// Whether `mix.lock` names every wanted package (`"jason": {:hex, ...}`).
fn covers(lock: &str, wanted: &[Wanted]) -> bool {
    wanted
        .iter()
        .all(|w| lock.contains(&format!("\"{}\": {{", w.name)))
}

/// Resolves afresh and writes the new lock to `locks/elixir/` (what `dev` does by itself).
fn relock(build_dir: &Path) -> Result<(), String> {
    let _ = std::fs::remove_file(build_dir.join(LOCK));
    for lock in ELIXIR.resolve(build_dir)? {
        let Some(project) = project_of(build_dir) else {
            continue;
        };
        let dest = locks_dir(project, LANG);
        std::fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
        let name = lock.file_name().ok_or("lock file name")?;
        std::fs::copy(&lock, dest.join(name)).map_err(|e| e.to_string())?;
    }
    Ok(())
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
    fn the_manifest_is_sorted_and_a_lock_must_name_every_package() {
        let wanted = |name: &str| Wanted {
            name: name.to_owned(),
            version: "~> 1.0".to_owned(),
            node_id: "a@1".to_owned(),
        };
        let list = [wanted("plug"), wanted("jason")];
        assert_eq!(manifest(&list), r#"{"jason":"~> 1.0","plug":"~> 1.0"}"#);
        let lock = "%{\n  \"jason\": {:hex, :jason, \"1.4.5\"},\n}\n";
        assert!(covers(lock, &list[1..]));
        assert!(!covers(lock, &list));
    }
}
