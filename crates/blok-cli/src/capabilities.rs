//! `blokctl check`: a node whose handler calls `ctx.kv`, in any language, declares
//! `effects: ["kv"]` (or `["kv.read"]`) in its contract (ADR 0050). The host refuses the call
//! otherwise (`capability_denied`); check says so before the first request does.

use std::path::Path;

use blok_domain::KV_READ;

use crate::project::LoadedProject;

/// How the handlers of a language (by file extension) reach `ctx.kv`, written without spaces.
fn kv_calls(extension: &str) -> &'static [&'static str] {
    match extension {
        "mjs" | "js" | "cjs" | "ts" | "mts" => &["ctx.kv", "ctx?.kv", "ctx[\"kv\"]", "ctx['kv']"],
        "py" => &[
            "ctx[\"kv\"]",
            "ctx['kv']",
            "ctx.get(\"kv\")",
            "ctx.get('kv')",
        ],
        "rb" | "php" => &["ctx[\"kv\"]", "ctx['kv']"],
        "ex" | "exs" => &["Blok.Kv"],
        "go" => &["blok.Kv(ctx)"],
        "rs" => &["kv().", "blok::kv"],
        "java" | "kt" => &["Blok.kv(ctx)"],
        "cs" => &["Blok.Kv."],
        "swift" | "dart" => &["Kv(ctx)"],
        _ => &[],
    }
}

/// A handler's own `kv` or `Kv`, which hides the one of the `blok` module (without spaces).
const OWN_KV: &[&str] = &["fnkv(", "classKv", "structKv"];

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
    let mut files: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    files.sort();
    files.into_iter().find_map(|file| {
        let calls = kv_calls(file.extension()?.to_str()?);
        if calls.is_empty() {
            return None;
        }
        let text = std::fs::read_to_string(&file).ok()?;
        let compact: String = text.split_whitespace().collect();
        calls
            .iter()
            .any(|call| compact.contains(call))
            .then_some(OWN_KV)?
            .iter()
            .all(|own| !compact.contains(own))
            .then(|| file.file_name()?.to_str().map(str::to_owned))?
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn finds_ctx_kv_in_the_other_languages() {
        let dir = std::env::temp_dir().join(format!("blok-kv-langs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let handlers = [
            ("a.rb", "ctx[\"kv\"].incr(\"hits\")"),
            ("a.php", "$ctx['kv']->incr('hits');"),
            ("a.ex", "Blok.Kv.incr(ctx, \"hits\")"),
            ("a.go", "n, err := blok.Kv(ctx).Incr(\"hits\", 1)"),
            ("a.rs", "let n = kv()\n    .incr(\"hits\", 1)?;"),
            ("a.java", "Blok.kv(ctx).incr(\"hits\");"),
            ("a.kt", "Blok.kv(ctx).incr(\"hits\")"),
            ("a.cs", "Blok.Kv.Incr(\"hits\");"),
            ("a.swift", "try Kv(ctx).incr(\"hits\")"),
            ("a.dart", "await Kv(ctx).incr('hits');"),
        ];
        for (file, body) in handlers {
            std::fs::write(dir.join(file), body).unwrap();
            assert_eq!(calls_kv(&dir).as_deref(), Some(file));
            std::fs::remove_file(dir.join(file)).unwrap();
        }
        let own = "class Kv { Kv(this.ctx); }\nfinal kept = Kv(ctx);";
        std::fs::write(dir.join("own.dart"), own).unwrap();
        assert_eq!(calls_kv(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
