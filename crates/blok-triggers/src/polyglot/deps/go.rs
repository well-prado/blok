//! Go modules (ADR 0042): an exact version per module in the generated `go.mod`; `go mod tidy`
//! over the generated worker writes the lock (`go.mod` with every requirement, and `go.sum`).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use super::{DepsBackend, Wanted, run_tool};
use crate::polyglot::PolyLang;

/// The generated worker's `go.mod` before any package.
pub(crate) const GO_MOD: &str = "module blokworker\n\ngo 1.21\n";

/// The Go backend.
#[derive(Debug)]
pub struct Go;

pub static GO: Go = Go;

/// `1.6.0` or `v1.6.0` (pre-release and build suffixes allowed), as `go.mod` needs it: `v1.6.0`.
fn module_version(version: &str) -> Option<String> {
    let bare = version.strip_prefix('v').unwrap_or(version);
    let core = bare.split(['-', '+']).next().unwrap_or_default();
    let parts: Vec<&str> = core.split('.').collect();
    let numeric = |p: &&str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    (parts.len() == 3 && parts.iter().all(numeric)).then(|| format!("v{bare}"))
}

/// The modules a `go.mod` requires directly (lines without `// indirect`).
fn direct_requires(go_mod: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_block = false;
    for line in go_mod.lines().map(str::trim) {
        let entry = if in_block {
            if line == ")" {
                in_block = false;
                continue;
            }
            line
        } else if line == "require (" {
            in_block = true;
            continue;
        } else if let Some(rest) = line.strip_prefix("require ") {
            rest
        } else {
            continue;
        };
        if !entry.contains("// indirect")
            && let Some(path) = entry.split_whitespace().next()
        {
            out.push(path.to_owned());
        }
    }
    out
}

impl DepsBackend for Go {
    fn lang(&self) -> PolyLang {
        PolyLang::Go
    }

    fn accepts_name(&self, name: &str) -> bool {
        let first = name.split('/').next().unwrap_or_default();
        name.contains('/')
            && first.contains('.')
            && !name.starts_with('/')
            && !name.ends_with('/')
            && !name.contains("..")
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._~-/+".contains(c))
    }

    fn check_version(&self, _name: &str, version: &str) -> Result<(), String> {
        module_version(version).map(|_| ()).ok_or_else(|| {
            "Go needs an exact module version such as 1.6.0 or v1.6.0 (Go resolves by minimum \
             version, so a range means nothing)"
                .to_owned()
        })
    }

    fn lock_files(&self) -> &'static [&'static str] {
        &["go.mod", "go.sum"]
    }

    fn write_manifest(&self, build_dir: &Path, wanted: &[Wanted]) -> Result<(), String> {
        let mut text = GO_MOD.to_owned();
        if !wanted.is_empty() {
            text.push_str("\nrequire (\n");
            for w in wanted {
                let version = module_version(&w.version)
                    .ok_or_else(|| format!("{}: not an exact version: {}", w.name, w.version))?;
                let _ = writeln!(text, "\t{} {version}", w.name);
            }
            text.push_str(")\n");
        }
        std::fs::write(build_dir.join("go.mod"), text).map_err(|e| format!("write go.mod: {e}"))
    }

    fn resolve(&self, build_dir: &Path) -> Result<Vec<PathBuf>, String> {
        let declared = std::fs::read_to_string(build_dir.join("go.mod"))
            .map(|m| direct_requires(&m))
            .map_err(|e| format!("read go.mod: {e}"))?;
        run_tool(PolyLang::Go, build_dir, "go", &["mod", "tidy"])?;
        let tidied = std::fs::read_to_string(build_dir.join("go.mod"))
            .map_err(|e| format!("read go.mod: {e}"))?;
        let undeclared: Vec<String> = direct_requires(&tidied)
            .into_iter()
            .filter(|path| !declared.contains(path))
            .collect();
        if !undeclared.is_empty() {
            return Err(format!(
                "Go handlers import {}, which no contract declares: add each to the node's \
                 uses.packages (`blokctl deps add <node id> <module>@<version>`)",
                undeclared.join(", ")
            ));
        }
        let sum = build_dir.join("go.sum");
        if !sum.is_file() {
            std::fs::write(&sum, "").map_err(|e| format!("write go.sum: {e}"))?;
        }
        Ok(vec![build_dir.join("go.mod"), sum])
    }

    fn install_frozen(&self, build_dir: &Path) -> Result<(), String> {
        run_tool(PolyLang::Go, build_dir, "go", &["mod", "download"]).map(|_| ())
    }

    fn docker_install(&self) -> &'static str {
        "cd /app/locks/go && GOMODCACHE=\"$BLOK_DEPS_CACHE/go\" go mod download"
    }

    fn cache_env(&self, cache_root: &Path) -> Vec<(String, String)> {
        vec![(
            "GOMODCACHE".to_owned(),
            cache_root.to_string_lossy().into_owned(),
        )]
    }

    fn latest(&self, name: &str) -> Result<String, String> {
        let dir = std::env::temp_dir().join(format!("blok-go-latest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        std::fs::write(dir.join("go.mod"), GO_MOD).map_err(|e| format!("write go.mod: {e}"))?;
        let query = format!("{name}@latest");
        let out = run_tool(PolyLang::Go, &dir, "go", &["list", "-m", "-json", &query]);
        let _ = std::fs::remove_dir_all(&dir);
        let info: serde_json::Value =
            serde_json::from_str(&out?).map_err(|e| format!("go list answered: {e}"))?;
        info.get("Version")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("no version of {name} found"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_versions_follow_go_modules() {
        assert!(GO.accepts_name("github.com/google/uuid"));
        assert!(GO.accepts_name("github.com/stripe/stripe-go/v82"));
        assert!(!GO.accepts_name("uuid"));
        assert!(!GO.accepts_name("com.stripe:stripe-java"));
        assert!(GO.check_version("x", "1.6.0").is_ok());
        assert!(GO.check_version("x", "v1.6.0-rc.1").is_ok());
        assert!(GO.check_version("x", "^1.6").is_err());
        assert!(GO.check_version("x", "1.6").is_err());
    }

    #[test]
    fn the_manifest_requires_each_module_at_its_version() {
        let dir = std::env::temp_dir().join(format!("blok-go-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wanted = [Wanted {
            name: "github.com/google/uuid".into(),
            version: "1.6.0".into(),
            node_id: "a/b@1".into(),
        }];
        GO.write_manifest(&dir, &wanted).unwrap();
        let text = std::fs::read_to_string(dir.join("go.mod")).unwrap();
        assert!(text.contains("\tgithub.com/google/uuid v1.6.0\n"), "{text}");
        assert_eq!(direct_requires(&text), ["github.com/google/uuid"]);
        let indirect = direct_requires("require golang.org/x/text v0.1.0 // indirect\n");
        assert_eq!(indirect, Vec::<String>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
