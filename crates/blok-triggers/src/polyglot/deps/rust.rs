//! Rust crates (ADR 0042): `[dependencies]` of the generated worker's `Cargo.toml`, a Cargo
//! version requirement each, with optional features: `"uuid": "1.11 features=v4,serde"`. The
//! lock is the generated `Cargo.toml` and the `Cargo.lock` that `cargo generate-lockfile` writes.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use super::{DepsBackend, Wanted, run_tool};
use crate::polyglot::PolyLang;

/// The Rust backend.
#[derive(Debug)]
pub struct Rust;

pub static RUST: Rust = Rust;

// The comment line is part of the build's fingerprint: it also retires caches marked fresh by a
// build whose binary went to CARGO_TARGET_DIR.
const HEAD: &str = r#"# Built with `cargo build --target-dir target`, whatever CARGO_TARGET_DIR says.
[package]
name = "blok-worker"
version = "0.0.0"
edition = "2021"
publish = false

[[bin]]
name = "worker"
path = "src/main.rs"

[dependencies]
"#;

/// What the worker's shim needs whatever the handlers declare.
const BUILT_IN: [(&str, &str, &str); 2] =
    [("serde", "1", "derive"), ("serde_json", "1", "raw_value")];

/// `"<requirement>[ features=a,b]"` as (requirement, features).
fn split_spec(spec: &str) -> Result<(String, Vec<String>), String> {
    let mut requirement = Vec::new();
    let mut features = Vec::new();
    for token in spec.split_whitespace() {
        if let Some(list) = token.strip_prefix("features=") {
            features.extend(list.split(',').filter(|f| !f.is_empty()).map(str::to_owned));
        } else if features.is_empty() {
            requirement.push(token);
        } else {
            return Err("put features=... after the version requirement".to_owned());
        }
    }
    let requirement = requirement.join(" ");
    let req_ok = !requirement.is_empty()
        && requirement
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".*^~<>=, -+".contains(c));
    let features_ok = features.iter().all(|f| {
        f.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-/".contains(c))
    });
    if req_ok && features_ok {
        Ok((requirement, features))
    } else {
        Err(
            "expected a Cargo version requirement (\"1.11\", \"^1.2\", \"=1.0.3\"), optionally \
             followed by features=a,b"
                .to_owned(),
        )
    }
}

/// The generated worker's `Cargo.toml` for `wanted` (exactly the old fixed manifest when empty).
pub(crate) fn manifest(wanted: &[Wanted]) -> Result<String, String> {
    let mut deps: BTreeMap<String, (String, Vec<String>)> = BUILT_IN
        .iter()
        .map(|(name, req, feature)| {
            (
                (*name).to_owned(),
                ((*req).to_owned(), vec![(*feature).to_owned()]),
            )
        })
        .collect();
    for w in wanted {
        let (requirement, features) = split_spec(&w.version)?;
        let entry = deps.entry(w.name.clone()).or_default();
        entry.0 = requirement;
        entry.1.extend(features);
    }
    let mut text = HEAD.to_owned();
    for (name, (requirement, mut features)) in deps {
        features.sort();
        features.dedup();
        let version = serde_json::Value::String(requirement).to_string();
        if features.is_empty() {
            let _ = writeln!(text, "{name} = {{ version = {version} }}");
        } else {
            let list: Vec<String> = features
                .iter()
                .map(|f| serde_json::Value::String(f.clone()).to_string())
                .collect();
            let _ = writeln!(
                text,
                "{name} = {{ version = {version}, features = [{}] }}",
                list.join(", ")
            );
        }
    }
    text.push_str("\n[workspace]\n");
    Ok(text)
}

impl DepsBackend for Rust {
    fn lang(&self) -> PolyLang {
        PolyLang::Rust
    }

    fn accepts_name(&self, name: &str) -> bool {
        name.len() <= 64
            && name.starts_with(|c: char| c.is_ascii_alphabetic())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    }

    fn check_version(&self, _name: &str, version: &str) -> Result<(), String> {
        split_spec(version).map(|_| ())
    }

    fn lock_files(&self) -> &'static [&'static str] {
        &["Cargo.toml", "Cargo.lock"]
    }

    fn write_manifest(&self, build_dir: &Path, wanted: &[Wanted]) -> Result<(), String> {
        std::fs::write(build_dir.join("Cargo.toml"), manifest(wanted)?)
            .map_err(|e| format!("write Cargo.toml: {e}"))
    }

    fn resolve(&self, build_dir: &Path) -> Result<Vec<PathBuf>, String> {
        run_tool(
            PolyLang::Rust,
            build_dir,
            "cargo",
            &["generate-lockfile", "--quiet"],
        )?;
        Ok(vec![
            build_dir.join("Cargo.toml"),
            build_dir.join("Cargo.lock"),
        ])
    }

    fn install_frozen(&self, build_dir: &Path) -> Result<(), String> {
        run_tool(
            PolyLang::Rust,
            build_dir,
            "cargo",
            &["fetch", "--locked", "--quiet"],
        )
        .map(|_| ())
    }

    fn docker_install(&self) -> &'static str {
        "cd /app/locks/rust && CARGO_HOME=\"$BLOK_DEPS_CACHE/rust\" cargo fetch --locked"
    }

    fn cache_env(&self, cache_root: &Path) -> Vec<(String, String)> {
        vec![(
            "CARGO_HOME".to_owned(),
            cache_root.to_string_lossy().into_owned(),
        )]
    }

    fn latest(&self, name: &str) -> Result<String, String> {
        let dir = std::env::temp_dir();
        let out = run_tool(
            PolyLang::Rust,
            &dir,
            "cargo",
            &["search", name, "--limit", "1"],
        )?;
        let prefix = format!("{name} = \"");
        out.lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .and_then(|rest| rest.split('"').next())
            .map(str::to_owned)
            .ok_or_else(|| format!("crates.io has no crate named {name}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_packages_the_manifest_is_the_fixed_one() {
        let text = manifest(&[]).unwrap();
        assert!(text.contains("serde = { version = \"1\", features = [\"derive\"] }\n"));
        assert!(text.contains("serde_json = { version = \"1\", features = [\"raw_value\"] }\n"));
        assert!(text.ends_with("\n[workspace]\n"));
    }

    #[test]
    fn crates_join_the_dependencies_with_their_features() {
        let wanted = [
            Wanted {
                name: "uuid".into(),
                version: "1.11 features=v4".into(),
                node_id: "a/b@1".into(),
            },
            Wanted {
                name: "serde".into(),
                version: "1.0.200 features=rc".into(),
                node_id: "a/b@1".into(),
            },
        ];
        let text = manifest(&wanted).unwrap();
        assert!(
            text.contains("uuid = { version = \"1.11\", features = [\"v4\"] }"),
            "{text}"
        );
        assert!(
            text.contains("serde = { version = \"1.0.200\", features = [\"derive\", \"rc\"] }"),
            "{text}"
        );
        assert!(RUST.check_version("x", ">= 1.2, < 2").is_ok());
        assert!(RUST.check_version("x", "features=v4 1").is_err());
        assert!(RUST.check_version("x", "").is_err());
        assert!(RUST.accepts_name("serde_json") && !RUST.accepts_name("github.com/x/y"));
    }
}
