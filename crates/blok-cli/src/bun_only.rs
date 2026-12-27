//! Nodes whose code needs Bun, in an app that runs JavaScript on Node.js (BLOK-529). Node.js runs
//! the rest of what the catalog holds; an import of `bun` fails there at the node's first call, so
//! `node add` turns `runtime.bun` on and `check` says it before a request does. A handler that asks
//! which runtime it is on and then calls `import("bun:sqlite")` runs on both, and is left alone.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use blok_domain::{RUNTIME_BUN, RUNTIME_NODEJS};
use blok_triggers::{LocalWorkerKind, discover_local_handler};

use crate::isolation_imports::{ImportKind, Lang, imports, js_loads, language_of};
use crate::project::{BlokProjectConfig, LoadedProject};

/// What an import without an extension may name, in the order Bun tries (the Node.js worker's
/// resolver tries the same ones).
const NAMED: [&str; 6] = [".ts", ".mjs", ".js", "/index.ts", "/index.mjs", "/index.js"];

fn loads_bun(lang: Lang, src: &str) -> bool {
    let of_bun = |name: &String| name == "bun" || name.starts_with("bun:");
    lang == Lang::Js && js_loads(src).iter().any(of_bun)
}

/// Whether the file at `path`, of a node's code and not of its tests, imports from Bun itself.
pub(crate) fn needs_bun(path: &str, src: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let of_tests = name.contains(".test.") || name.contains(".spec.");
    let lang = language_of(Path::new(path)).filter(|_| !of_tests);
    lang.is_some_and(|lang| loads_bun(lang, src))
}

/// One line per node whose handler, or a file it imports, needs Bun while the app runs it on
/// Node.js.
pub(crate) fn problems(
    dir: &Path,
    project: &BlokProjectConfig,
    loaded: &LoadedProject,
) -> Vec<String> {
    let enabled = &project.runtimes.enabled;
    if enabled.contains_key(RUNTIME_BUN) || !enabled.contains_key(RUNTIME_NODEJS) {
        return Vec::new();
    }
    let line = |(id, contract): (&String, &PathBuf)| {
        let (kind, handler) = discover_local_handler(contract, false)?;
        let file = (kind == LocalWorkerKind::NodeJs).then(|| reaches_bun(handler))??;
        let file = file.strip_prefix(dir).unwrap_or(&file).display();
        Some(format!(
            "{id}: {file} imports from \"bun\", and this app runs it on Node.js, which has no such module"
        ))
    };
    loaded.contract_paths.iter().filter_map(line).collect()
}

/// The first file, from `handler` on through its relative imports, that imports from Bun.
fn reaches_bun(handler: PathBuf) -> Option<PathBuf> {
    let mut seen = BTreeSet::new();
    let mut left = vec![handler];
    while let Some(file) = left.pop() {
        if !seen.insert(file.clone()) {
            continue;
        }
        let Some(lang) = language_of(&file) else {
            continue;
        };
        let Ok(src) = std::fs::read_to_string(&file) else {
            continue;
        };
        if loads_bun(lang, &src) {
            return Some(file);
        }
        for import in imports(lang, &src) {
            if let ImportKind::Relative(spec) = &import.kind {
                left.extend(file.parent().and_then(|folder| resolve(folder, spec)));
            }
        }
    }
    None
}

fn resolve(folder: &Path, spec: &str) -> Option<PathBuf> {
    let named = folder.join(spec);
    let found = if named.is_file() {
        Some(named)
    } else {
        let with = |end: &&str| PathBuf::from(format!("{}{end}", named.display()));
        NAMED.iter().map(with).find(|path| path.is_file())
    };
    found?.canonicalize().ok()
}

#[cfg(test)]
mod tests {
    use super::needs_bun;

    #[test]
    fn only_code_that_imports_from_bun_needs_it() {
        assert!(needs_bun(
            "nodes/v1/pg/run/run.ts",
            "import { SQL } from \"bun\";"
        ));
        assert!(needs_bun(
            "lib/db.ts",
            "import { Database } from 'bun:sqlite';"
        ));
        assert!(!needs_bun(
            "run.test.ts",
            "import { test } from \"bun:test\";"
        ));
        assert!(!needs_bun(
            "run.ts",
            "// from \"bun\"\nimport { call } from \"../lib/bun\";"
        ));
        assert!(!needs_bun(
            "run.mjs",
            "const db = globalThis.Bun ? await import(\"bun:sqlite\") : await import(\"node:sqlite\");"
        ));
        assert!(!needs_bun("queries/run.sql", "SELECT 1"));
    }
}
