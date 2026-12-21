//! `blokctl check`: a node whose JavaScript, TypeScript or Python handler calls `ctx.kv` declares
//! `effects: ["kv"]` (or `["kv.read"]`) in its contract (ADR 0050). The host refuses the call
//! otherwise (`capability_denied`); check says so before the first request does.

use std::path::Path;

use blok_domain::KV_READ;

use crate::project::LoadedProject;

/// Handler files read: the languages whose worker hands `ctx.kv` over today.
const HANDLER_EXTENSIONS: &[&str] = &["mjs", "js", "cjs", "ts", "mts", "py"];

/// How a handler reaches `ctx.kv` in each of those languages.
const KV_CALLS: &[&str] = &[
    "ctx.kv",
    "ctx?.kv",
    "ctx[\"kv\"]",
    "ctx['kv']",
    "ctx.get(\"kv\")",
    "ctx.get('kv')",
];

/// One line per node whose handler calls `ctx.kv` with no `kv` effect.
pub(crate) fn undeclared_kv(loaded: &LoadedProject) -> Vec<String> {
    let mut found = Vec::new();
    for (id, path) in &loaded.contract_paths {
        let Some(contract) = loaded.contracts.get(id) else {
            continue;
        };
        if contract
            .effects
            .iter()
            .any(|e| e == blok_engine::KV_EFFECT || e == KV_READ)
        {
            continue;
        }
        let Some(dir) = path.parent() else {
            continue;
        };
        if let Some(file) = calls_kv(dir) {
            found.push(format!(
                "{id}: {file} calls ctx.kv, but its contract declares no \"kv\" effect; add \"effects\": [\"kv\"] ([\"kv.read\"] if it only reads)"
            ));
        }
    }
    found
}

/// The first handler file in the node's own folder that calls `ctx.kv`.
fn calls_kv(dir: &Path) -> Option<String> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut files: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| HANDLER_EXTENSIONS.contains(&e))
        })
        .collect();
    files.sort();
    files.into_iter().find_map(|file| {
        let text = std::fs::read_to_string(&file).ok()?;
        let compact: String = text.split_whitespace().collect();
        KV_CALLS
            .iter()
            .any(|call| compact.contains(call))
            .then(|| file.file_name()?.to_str().map(str::to_owned))?
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn finds_ctx_kv_in_javascript_and_python_handlers() {
        let dir = std::env::temp_dir().join(format!("blok-kv-scan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.contract.json"), "{}").unwrap();
        assert_eq!(calls_kv(&dir), None);
        std::fs::write(
            dir.join("a.py"),
            "def execute(i, ctx):\n    return {'n': ctx[\"kv\"].incr('hits')}\n",
        )
        .unwrap();
        assert_eq!(calls_kv(&dir).as_deref(), Some("a.py"));
        std::fs::remove_file(dir.join("a.py")).unwrap();
        std::fs::write(
            dir.join("a.ts"),
            "export default async (i, ctx) => ({ n: await ctx\n  .kv.incr('hits') });\n",
        )
        .unwrap();
        assert_eq!(calls_kv(&dir).as_deref(), Some("a.ts"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
