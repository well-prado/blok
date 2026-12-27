//! What `blokctl check` says about schemas the host cannot hold a value to: a keyword it does not
//! check (`not`, `if`, ...; BLOK-141) and a `pattern` that does not compile (BLOK-355). Both let
//! every value pass, so whoever wrote them thinks the input is guarded.

use std::path::Path;

use blok_domain::Problem;
use serde_json::Value;

use crate::commands::check::Report;
use crate::project::LoadedProject;

/// One line for each thing in the schema `raw`, the part `side` of the file `path`, that is not
/// checked.
pub fn unchecked(path: &Path, side: &str, raw: &Value) -> Vec<String> {
    let line = |what: &str, why: &str| {
        format!(
            "{}: {side} {what} is not checked by the host{why}; values it would refuse pass.",
            path.display()
        )
    };
    let keywords = blok_domain::unchecked_keywords(raw);
    let patterns = blok_domain::bad_patterns(raw);
    keywords
        .iter()
        .map(|what| line(what, ""))
        .chain(
            patterns
                .iter()
                .map(|(what, why)| line(what, &format!(" ({why})"))),
        )
        .collect()
}

/// The same for the schemas of every workflow: a route's `body` and `query`, a tool's `body` and each step's
/// `output`.
pub fn in_workflows(project_dir: &Path, loaded: &LoadedProject) -> Vec<String> {
    let mut out = Vec::new();
    for (id, wf) in &loaded.workflows {
        let Some(path) = loaded.workflow_paths.get(id) else {
            continue;
        };
        // A JSON file is read as it was written: the typed workflow has lost the keywords BLOK
        // does not know. A `.ts` or `.rs` one is typed already.
        let doc = written(path, project_dir).or_else(|| serde_json::to_value(wf).ok());
        let Some(doc) = doc else { continue };
        for (part, at) in [
            ("body", "/trigger/http/body"),
            ("query", "/trigger/http/query"),
            ("body", "/trigger/mcp/body"),
            ("input", "/input"),
        ] {
            if let Some(schema) = doc.pointer(at) {
                out.extend(unchecked(path, part, schema));
            }
        }
        step_outputs(&doc, &mut |name, schema| {
            out.extend(unchecked(path, &format!("step \"{name}\" output"), schema));
        });
    }
    out
}

/// The JSON workflow file `path` with its schemas' `$ref`s read; `None` for another kind of file.
fn written(path: &Path, project_dir: &Path) -> Option<Value> {
    if path.extension().is_none_or(|e| e != "json") {
        return None;
    }
    let raw = std::fs::read_to_string(path).ok()?;
    let mut doc: Value = serde_json::from_str(&raw).ok()?;
    crate::project::resolve_schema_refs(&mut doc, path, project_dir).ok()?;
    Some(doc)
}

/// Calls `see` with each step's name and `output` schema. Inputs, results and responses are data,
/// and may hold an `output` of their own.
fn step_outputs(doc: &Value, see: &mut dyn FnMut(&str, &Value)) {
    match doc {
        Value::Object(map) => {
            if let (Some(node), Some(output)) = (map.get("node"), map.get("output")) {
                let name = map.get("name").unwrap_or(node);
                see(name.as_str().unwrap_or_default(), output);
            }
            for (key, value) in map {
                if !["inputs", "output", "result", "response"].contains(&key.as_str()) {
                    step_outputs(value, see);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|v| step_outputs(v, see)),
        _ => {}
    }
}

/// The warning block of `blokctl check` (empty when every schema is checked whole).
pub(crate) fn report(loaded: &LoadedProject, report: &mut Report) {
    let head = format!(
        "\nSchemas: {} warning(s). These schemas use keywords or patterns the host does not check; \
         express them with what it does (type, enum, const, a pattern without look-around, ...) or \
         check them in the node.\n",
        loaded.unchecked_keywords.len()
    );
    let hint = "Say it with a keyword the host checks, or check it in the node.";
    let lines = loaded.unchecked_keywords.iter();
    let found = lines
        .map(|line| Problem::new("unchecked-schema", hint, line))
        .collect();
    report.findings(false, &head, found);
}
