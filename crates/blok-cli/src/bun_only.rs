//! Nodes whose code needs Bun, in an app that runs JavaScript on Node.js (BLOK-529). Node.js runs
//! the rest of what the catalog holds; an import of `bun` fails there at the node's first call, so
//! `node add` turns `runtime.bun` on and `check` says it before a request does. A handler that asks
//! which runtime it is on and then calls `import("bun:sqlite")` runs on both, and is left alone.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use blok_domain::{RUNTIME_BUN, RUNTIME_NODEJS};
use blok_triggers::{LocalWorkerKind, discover_local_handler};

use crate::isolation_imports::{Import, ImportKind, Lang, imports, js_loads, language_of};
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
    let mut files = Files::default();
    let line = |(id, contract): (&String, &PathBuf)| {
        let (kind, handler) = discover_local_handler(contract, false)?;
        let file = (kind == LocalWorkerKind::NodeJs).then(|| files.reaches_bun(handler))??;
        let file = file.strip_prefix(dir).unwrap_or(&file).display();
        Some(format!(
            "{id}: {file} imports from \"bun\", and this app runs it on Node.js, which has no such module"
        ))
    };
    loaded.contract_paths.iter().filter_map(line).collect()
}

/// The files read so far. Many nodes import one shared module, which is then read once and not once
/// for each of them (BLOK-639).
#[derive(Default)]
struct Files(BTreeMap<PathBuf, Code>);

/// What a file imports: whether from Bun itself, and which files of the project.
#[derive(Default)]
struct Code {
    needs_bun: bool,
    files: Vec<PathBuf>,
}

impl Files {
    fn read(&mut self, file: &Path) -> &Code {
        self.0
            .entry(file.to_path_buf())
            .or_insert_with(|| read_code(file).unwrap_or_default())
    }

    /// The first file, from `handler` on through its relative imports, that imports from Bun.
    fn reaches_bun(&mut self, handler: PathBuf) -> Option<PathBuf> {
        let mut seen = BTreeSet::new();
        let mut left = vec![handler];
        while let Some(file) = left.pop() {
            if seen.contains(&file) {
                continue;
            }
            let code = self.read(&file);
            if code.needs_bun {
                return Some(file);
            }
            left.extend(code.files.iter().cloned());
            seen.insert(file);
        }
        None
    }
}

/// `None` for a file that is no code or that cannot be read.
fn read_code(file: &Path) -> Option<Code> {
    let lang = language_of(file)?;
    let src = std::fs::read_to_string(file).ok()?;
    let folder = file.parent()?;
    let named = |import: Import| match import.kind {
        ImportKind::Relative(spec) => resolve(folder, &spec),
        _ => None,
    };
    Some(Code {
        needs_bun: loads_bun(lang, &src),
        files: imports(lang, &src).into_iter().filter_map(named).collect(),
    })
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
    #![allow(clippy::unwrap_used)]

    use super::{Files, needs_bun};

    /// BLOK-639: 160 nodes on one module of 60 KB took half a minute, most of it reading that
    /// module again.
    #[test]
    fn a_module_many_nodes_import_is_read_once() {
        let dir = std::env::temp_dir().join(format!("blok-bun-once-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
        write("lib.mjs", "import { db } from './db.mjs';");
        write(
            "db.mjs",
            "import { lib } from './lib.mjs';\nimport { SQL } from 'bun';",
        );
        write("a.mjs", "import { lib } from './lib.mjs';");
        write("b.mjs", "import { lib } from './lib.mjs';");
        write("c.mjs", "export default () => ({});");
        let mut files = Files::default();
        let bun = Some(dir.join("db.mjs"));
        assert_eq!(files.reaches_bun(dir.join("a.mjs")), bun);
        // Changed since: a second reading would find nothing.
        write("db.mjs", "");
        assert_eq!(files.reaches_bun(dir.join("b.mjs")), bun);
        assert_eq!(files.reaches_bun(dir.join("c.mjs")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
