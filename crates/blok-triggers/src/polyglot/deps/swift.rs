//! Swift packages: `.package(url:exact:)` entries of the generated `Package.swift`, each handler
//! target depending on the products its node names; locked by `SwiftPM` in `Package.resolved` and
//! built with `--force-resolved-versions`.
//!
//! The contract entry is the package URL with the exact version and the products:
//! `"https://github.com/apple/swift-collections": "1.1.4 Collections"`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use super::{DepsBackend, Wanted, cache_root, run_tool};
use crate::polyglot::PolyLang;
use crate::polyglot::build::quoted;

#[derive(Debug)]
pub struct Swift;

pub static SWIFT: Swift = Swift;

pub const LOCK: &str = "Package.resolved";
/// Resolve and build only from `Package.resolved`: a stale one fails instead of re-resolving.
pub const FROZEN: &str = "--force-resolved-versions";

/// `(version, products)` of a contract value `"1.1.4 Collections DequeModule"`.
pub fn split_version(raw: &str) -> (&str, Vec<&str>) {
    let mut parts = raw.split_whitespace();
    let version = parts.next().unwrap_or("");
    (version, parts.collect())
}

/// `SwiftPM`'s identity of a package URL: its last path segment without `.git`, lowercased.
pub fn identity(url: &str) -> String {
    let last = url.trim_end_matches('/').rsplit('/').next().unwrap_or(url);
    last.strip_suffix(".git")
        .unwrap_or(last)
        .to_ascii_lowercase()
}

/// The `dependencies:` lines of the package: one `.package(url:exact:)` per URL.
pub fn package_lines(wanted: &[Wanted]) -> String {
    let mut out = String::new();
    let mut last = "";
    for w in wanted {
        if w.name != last {
            let (version, _) = split_version(&w.version);
            let _ = writeln!(
                out,
                "        .package(url: {}, exact: {}),",
                quoted(&w.name),
                quoted(version)
            );
            last = &w.name;
        }
    }
    out
}

/// The `.product(name:package:)` dependencies of a target whose node declares `packages`.
pub fn products(packages: &BTreeMap<String, String>) -> Vec<String> {
    packages
        .iter()
        .flat_map(|(url, version)| {
            let package = identity(url);
            split_version(version)
                .1
                .into_iter()
                .map(move |product| {
                    format!(
                        ".product(name: {}, package: {})",
                        quoted(product),
                        quoted(&package)
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// `SwiftPM` takes its cache as a flag: `--cache-path ~/.cache/blok/deps/swift`.
pub fn cache_args() -> Vec<String> {
    vec![
        "--cache-path".to_owned(),
        cache_root(PolyLang::Swift).display().to_string(),
    ]
}

fn swift_package(build_dir: &Path, sub: &str, extra: &[&str]) -> Result<String, String> {
    let cache = cache_args();
    let mut args: Vec<&str> = vec!["package"];
    args.extend(cache.iter().map(String::as_str));
    args.push(sub);
    args.extend_from_slice(extra);
    run_tool(PolyLang::Swift, build_dir, "swift", &args)
}

impl DepsBackend for Swift {
    fn lang(&self) -> PolyLang {
        PolyLang::Swift
    }

    /// A package URL (`https://github.com/apple/swift-collections`).
    fn accepts_name(&self, name: &str) -> bool {
        name.starts_with("https://")
            && !identity(name).is_empty()
            && !name.contains(['"', '\\', ' '])
    }

    /// An exact version followed by the products the node imports: `1.1.4 Collections`.
    fn check_version(&self, _name: &str, version: &str) -> Result<(), String> {
        let (exact, products) = split_version(version);
        let numeric = exact.split('.').count() == 3
            && exact
                .split('.')
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
        if !numeric {
            return Err(
                "Swift needs an exact version, then the products: \"1.1.4 Collections\"".to_owned(),
            );
        }
        if products.is_empty() || products.iter().any(|p| p.contains(['"', '\\'])) {
            return Err(
                "name the products the node imports after the version: \"1.1.4 Collections\""
                    .to_owned(),
            );
        }
        Ok(())
    }

    fn lock_files(&self) -> &'static [&'static str] {
        &[LOCK]
    }

    /// A worker build has written the whole package already (its targets name the products);
    /// `deps lock` gets one with the dependencies alone: resolving needs no target.
    fn write_manifest(&self, build_dir: &Path, wanted: &[Wanted]) -> Result<(), String> {
        let path = build_dir.join("Package.swift");
        if path.is_file() {
            return Ok(());
        }
        let manifest = format!(
            "// swift-tools-version:5.9\nimport PackageDescription\n\nlet package = Package(\n    name: \"BlokWorker\",\n    dependencies: [\n{}    ],\n    targets: []\n)\n",
            package_lines(wanted)
        );
        std::fs::write(&path, manifest).map_err(|e| format!("write Package.swift: {e}"))
    }

    fn resolve(&self, build_dir: &Path) -> Result<Vec<PathBuf>, String> {
        let _ = std::fs::remove_file(build_dir.join(LOCK));
        swift_package(build_dir, "resolve", &[])?;
        Ok(vec![build_dir.join(LOCK)])
    }

    fn install_frozen(&self, build_dir: &Path) -> Result<(), String> {
        swift_package(build_dir, "resolve", &[FROZEN]).map(drop)
    }

    /// The lock alone cannot be resolved (`SwiftPM` needs the package): the stage's `blokctl
    /// build` resolves it with `--force-resolved-versions` into the same cache.
    fn docker_install(&self) -> &'static str {
        "true"
    }

    /// `SwiftPM` takes its cache as a flag (see [`cache_args`]), not a variable.
    fn cache_env(&self, _cache_root: &Path) -> Vec<(String, String)> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::{DepsBackend, SWIFT, Wanted, identity, package_lines, products};

    #[test]
    fn a_url_with_version_and_products_becomes_a_package_and_target_products() {
        let wanted = [Wanted {
            name: "https://github.com/apple/swift-collections.git".into(),
            version: "1.1.4 Collections DequeModule".into(),
            node_id: "a".into(),
        }];
        assert_eq!(identity(&wanted[0].name), "swift-collections");
        let lines = package_lines(&wanted);
        assert!(lines.contains("exact: \"1.1.4\""), "{lines}");
        let node = [(wanted[0].name.clone(), wanted[0].version.clone())].into();
        let deps = products(&node);
        assert_eq!(deps.len(), 2);
        assert!(deps[0].contains("package: \"swift-collections\""));
        assert_eq!(
            products(&std::collections::BTreeMap::new()),
            Vec::<String>::new()
        );
    }

    #[test]
    fn swift_needs_an_exact_version_and_products() {
        let url = "https://github.com/apple/swift-collections";
        assert!(SWIFT.accepts_name(url) && !SWIFT.accepts_name("collections"));
        assert!(SWIFT.check_version(url, "1.1.4 Collections").is_ok());
        assert!(SWIFT.check_version(url, "1.1.4").is_err());
        assert!(SWIFT.check_version(url, "^1.1 Collections").is_err());
    }
}
