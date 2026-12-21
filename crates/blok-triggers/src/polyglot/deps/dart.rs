//! Dart packages: `dependencies` of the generated `pubspec.yaml` (beside the worker's own `blok`
//! package), locked by pub in `pubspec.lock`, installed with `dart pub get --enforce-lockfile`.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use super::{DepsBackend, Wanted, run_tool};
use crate::polyglot::PolyLang;

#[derive(Debug)]
pub struct Dart;

pub static DART: Dart = Dart;

pub const PUBSPEC: &str = "pubspec.yaml";
pub const LOCK: &str = "pubspec.lock";
/// The `blok` package handlers import, as a path package of the worker.
pub const BLOK_PUBSPEC: &str = "name: blok\nenvironment:\n  sdk: ^3.0.0\n";
const GET_LOCKED: &[&str] = &["pub", "get", "--enforce-lockfile"];

/// The worker's `pubspec.yaml`: `blok` from its folder plus every wanted package once.
pub fn pubspec(wanted: &[Wanted]) -> String {
    let mut out = String::from(
        "name: blok_worker\npublish_to: none\nenvironment:\n  sdk: ^3.0.0\ndependencies:\n  blok:\n    path: blok\n",
    );
    let mut last = "";
    for w in wanted {
        if w.name != last {
            let _ = writeln!(
                out,
                "  {}: {}",
                w.name,
                super::super::build::quoted(&w.version)
            );
            last = &w.name;
        }
    }
    out
}

fn write_file(dir: &Path, rel: &str, contents: &str) -> Result<(), String> {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    std::fs::write(&path, contents).map_err(|e| format!("write {rel}: {e}"))
}

impl DepsBackend for Dart {
    fn lang(&self) -> PolyLang {
        PolyLang::Dart
    }

    /// A pub package name: lowercase letters, digits and `_`, not starting with a digit.
    fn accepts_name(&self, name: &str) -> bool {
        name.chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    }

    /// A pub version constraint: `^1.19.0`, `1.19.1`, `>=1.18.0 <2.0.0`, `any`.
    fn check_version(&self, _name: &str, version: &str) -> Result<(), String> {
        let ok = version == "any"
            || (version.chars().any(|c| c.is_ascii_digit())
                && version.chars().all(|c| {
                    c.is_ascii_alphanumeric()
                        || matches!(c, '.' | '-' | '+' | '^' | '<' | '>' | '=' | ' ')
                }));
        if ok {
            Ok(())
        } else {
            Err("not a pub version constraint (^1.19.0, >=1.18.0 <2.0.0)".to_owned())
        }
    }

    fn lock_files(&self) -> &'static [&'static str] {
        &[LOCK]
    }

    fn write_manifest(&self, build_dir: &Path, wanted: &[Wanted]) -> Result<(), String> {
        write_file(build_dir, "blok/pubspec.yaml", BLOK_PUBSPEC)?;
        write_file(
            build_dir,
            "blok/lib/blok.dart",
            crate::polyglot::scripted::DART_BLOK,
        )?;
        write_file(build_dir, PUBSPEC, &pubspec(wanted))
    }

    fn resolve(&self, build_dir: &Path) -> Result<Vec<PathBuf>, String> {
        let _ = std::fs::remove_file(build_dir.join(LOCK));
        run_tool(PolyLang::Dart, build_dir, "dart", &["pub", "get"])?;
        Ok(vec![build_dir.join(LOCK)])
    }

    fn install_frozen(&self, build_dir: &Path) -> Result<(), String> {
        run_tool(PolyLang::Dart, build_dir, "dart", GET_LOCKED).map(drop)
    }

    /// The lock alone cannot be fetched (pub needs the pubspec): the stage's `blokctl build` runs
    /// `dart pub get --enforce-lockfile` into the same cache.
    fn docker_install(&self) -> &'static str {
        "true"
    }

    fn cache_env(&self, cache_root: &Path) -> Vec<(String, String)> {
        vec![("PUB_CACHE".to_owned(), cache_root.display().to_string())]
    }
}

#[cfg(test)]
mod tests {
    use super::{DART, DepsBackend, Wanted, pubspec};

    #[test]
    fn the_pubspec_keeps_blok_and_lists_each_package_once() {
        let w = |node: &str| Wanted {
            name: "collection".into(),
            version: "^1.19.0".into(),
            node_id: node.into(),
        };
        let spec = pubspec(&[w("a"), w("b")]);
        assert!(spec.contains("  blok:\n    path: blok\n"), "{spec}");
        assert_eq!(spec.matches("collection: \"^1.19.0\"").count(), 1, "{spec}");
        assert!(DART.accepts_name("collection") && !DART.accepts_name("Humanizer"));
        assert!(DART.check_version("c", ">=1.18.0 <2.0.0").is_ok());
        assert!(DART.check_version("c", "\"; rm").is_err());
    }
}
